use super::SuzApp;
use crate::commands::Suggestion;
use gpui::{AppContext as _, Context, Task};
use std::path::{Path, PathBuf};
struct Entry {
    name: String,
    lower: String,
    path: PathBuf,
    directory: bool,
}

pub struct Picker {
    dir: PathBuf,
    files: Vec<Entry>,
    matches: Vec<usize>,
    cursor: usize,
    scan: Option<Task<()>>,
    error: Option<String>,
}

fn score(name: &str, query: &str) -> Option<usize> {
    let mut chars = name.chars().enumerate();
    let mut first = None;
    let mut end = 0;
    for c in query.chars() {
        let (pos, _) = chars.find(|(_, v)| *v == c)?;
        first.get_or_insert(pos);
        end = pos;
    }
    Some(first.unwrap_or(0) + end)
}

fn list(dir: &Path) -> std::io::Result<Vec<Entry>> {
    let mut files = Vec::new();
    for item in std::fs::read_dir(dir)?.flatten() {
        let path = item.path();
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        let Ok(metadata) = item.metadata() else {
            continue;
        };
        let directory = metadata.is_dir();
        if !directory
            && !(metadata.is_file()
                && matches!(
                    image::ImageFormat::from_path(&path),
                    Ok(image::ImageFormat::Jpeg
                        | image::ImageFormat::Png
                        | image::ImageFormat::WebP
                        | image::ImageFormat::Gif
                        | image::ImageFormat::Bmp)
                ))
        {
            continue;
        }
        files.push(Entry {
            name: name.to_owned(),
            lower: name.to_lowercase(),
            path,
            directory,
        });
    }
    files.sort_by(|a, b| {
        b.directory
            .cmp(&a.directory)
            .then_with(|| a.lower.cmp(&b.lower))
    });
    Ok(files)
}

impl Picker {
    pub fn filter(&mut self, input: &str) {
        let query = input.to_lowercase();
        let mut hits: Vec<_> = self
            .files
            .iter()
            .enumerate()
            .filter_map(|(i, e)| Some((score(&e.lower, &query)?, i)))
            .collect();
        if !query.is_empty() {
            hits.sort_unstable();
        }
        self.matches = hits.into_iter().map(|(_, i)| i).collect();
        self.cursor = 0;
    }

    pub fn move_by(&mut self, delta: isize) {
        self.cursor = self
            .cursor
            .saturating_add_signed(delta)
            .min(self.matches.len().saturating_sub(1));
    }

    fn first_visible(&self) -> usize {
        self.cursor
            .saturating_sub(5)
            .min(self.matches.len().saturating_sub(10))
    }

    pub fn rows(&self) -> (Vec<Suggestion>, usize) {
        let start = self.first_visible();
        let mut rows: Vec<_> = self
            .matches
            .iter()
            .skip(start)
            .take(10)
            .map(|&i| {
                let file = &self.files[i];
                Suggestion {
                    display: format!("{}{}", file.name, if file.directory { "/" } else { "" }),
                    detail: if file.directory {
                        "Open folder"
                    } else {
                        "Set wallpaper"
                    }
                    .into(),
                    fill: String::new(),
                }
            })
            .collect();
        if rows.is_empty() {
            let message = self.error.as_deref().unwrap_or(if self.scan.is_some() {
                "Loading…"
            } else {
                "No matching images or folders"
            });
            rows.push(Suggestion {
                display: message.into(),
                detail: "Backspace: parent".into(),
                fill: String::new(),
            });
        }
        (rows, self.cursor - start)
    }

    pub fn location(&self) -> String {
        let home = dirs::home_dir().unwrap_or_default();
        let relative = self.dir.strip_prefix(home).unwrap_or(&self.dir);
        format!(
            "~/{}  ·  ↑↓ choose, Enter open, Backspace up",
            relative.display()
        )
    }
}

impl SuzApp {
    pub(super) fn browse(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        self.command.input.clear();
        self.command.selected = false;
        let path = dir.clone();
        let scan = cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { list(&path) }).await;
            let _ = this.update(cx, |app, cx| {
                let Some(picker) = app.command.picker.as_mut() else {
                    return;
                };
                picker.scan = None;
                match result {
                    Ok(files) => picker.files = files,
                    Err(e) => picker.error = Some(e.to_string()),
                }
                picker.filter(&app.command.input);
                cx.notify();
            });
        });
        self.command.picker = Some(Picker {
            dir,
            files: Vec::new(),
            matches: Vec::new(),
            cursor: 0,
            scan: Some(scan),
            error: None,
        });
        cx.notify();
    }

    pub fn parent_directory(&mut self, cx: &mut Context<Self>) {
        if let Some(picker) = &self.command.picker {
            if dirs::home_dir().as_ref() != Some(&picker.dir) {
                if let Some(parent) = picker.dir.parent() {
                    self.browse(parent.to_owned(), cx);
                }
            }
        }
    }

    pub fn choose_background(&mut self, row: Option<usize>, cx: &mut Context<Self>) {
        let Some(picker) = &self.command.picker else {
            return;
        };
        let index = row.map_or(picker.cursor, |r| picker.first_visible() + r);
        let Some(&i) = picker.matches.get(index) else {
            return;
        };
        let file = &picker.files[i];
        let path = file.path.clone();
        if file.directory {
            self.browse(path, cx);
        } else {
            self.close_command(cx);
            self.load_background(path, true, cx);
        }
    }

    pub(super) fn load_background(&mut self, path: PathBuf, save: bool, cx: &mut Context<Self>) {
        self.wallpaper_task = Some(cx.spawn(async move |this, cx| {
            let source = path.clone();
            let result = cx
                .background_spawn(async move { crate::artwork::decode_wallpaper(&source) })
                .await;
            let _ = this.update(cx, |app, cx| match result {
                Ok(image) => {
                    if let Some(old) = app.wallpaper.replace(image) {
                        cx.drop_image(old, None);
                    }
                    if save {
                        app.persistence
                            .settings([("wallpaper", Some(path.to_string_lossy().into_owned()))]);
                    }
                    cx.notify();
                }
                Err(e) => app.toast_error(format!("Cannot load background: {e}"), cx),
            });
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fuzzy_matches_are_ordered_and_unicode_safe() {
        assert!(score("blue.png", "blp") < score("my_blue.png", "blp"));
        assert!(score("海の空.jpg", "海空").is_some());
        assert!(score("blue.png", "lb").is_none());
    }
}
