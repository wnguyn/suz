#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepeatSetting {
    Off,
    All,
    One,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShuffleTarget {
    Queue,
    Library,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibrarySort {
    Title,
    Artist,
    Date,
    Random,
}
impl LibrarySort {
    pub fn parse(value: &str) -> Option<Self> {
        [Self::Title, Self::Artist, Self::Date, Self::Random]
            .into_iter()
            .find(|s| s.name() == value)
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Title => "title",
            Self::Artist => "artist",
            Self::Date => "date",
            Self::Random => "random",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ParsedCommand {
    Sort(LibrarySort),
    AlbumTop,
    AlbumBottom,
    Connect {
        url: String,
    },
    Servers,
    ServerUse {
        name: String,
    },
    ServerAdd {
        name: String,
    },
    ServerRemove {
        name: String,
    },
    Disconnect,
    Sync,
    Next,
    Prev,
    Pause,
    Resume,
    Volume {
        percent: u8,
    },
    CycleRepeat,
    Repeat {
        mode: RepeatSetting,
    },
    Shuffle {
        target: ShuffleTarget,
        value: Option<bool>,
    },
    Reload,
    Transcode(bool),
    Background,
    Quit,
}
impl ParsedCommand {
    pub fn record_in_history(&self) -> bool {
        !matches!(self, Self::Connect { .. } | Self::ServerAdd { .. })
    }
}

pub struct CommandSpec {
    pub name: &'static str,
    usage: &'static str,
    pub summary: &'static str,
}
const fn spec(name: &'static str, usage: &'static str, summary: &'static str) -> CommandSpec {
    CommandSpec {
        name,
        usage,
        summary,
    }
}
impl CommandSpec {
    pub fn display_usage(&self) -> String {
        format!(":{}{}", self.name, self.usage)
    }
}
pub const COMMANDS: &[CommandSpec] = &[
    spec(
        "reload",
        "",
        "Reload SQLite, find new albums and missing covers",
    ),
    spec("bg", "", "Choose a background image from home"),
    spec("trant", "", "Request Opus at 128 kbps"),
    spec("tranf", "", "Use original audio"),
    spec(
        "connect",
        " <url>",
        "Enter username and password in the next prompts",
    ),
    spec("serverlist", "", "List saved servers"),
    spec("serveruse", " <name>", "Switch server"),
    spec("serveradd", " <name>", "Save a server using prompts"),
    spec("serverremove", " <name>", "Remove a saved server"),
    spec("gu", "", "Jump to the top of the album list"),
    spec("gd", "", "Jump to the bottom of the album list"),
    spec("updt", "", "Sync the full library from Navidrome"),
    spec("disconnect", "", "Disconnect and keep the local cache"),
    spec("n", "", "Next track"),
    spec("pl", "", "Previous track"),
    spec("pa", "", "Pause playback"),
    spec("r", "", "Resume playback"),
    spec("v", "<0-100>", "Set volume, e.g. :v50"),
    spec("rpt", "", "Cycle repeat · rptoff / rptall / rptone"),
    spec(
        "shuffle",
        "[queue|library][on|off]",
        "Toggle shuffle, e.g. :shufflequeueon",
    ),
    spec("srtt", "", "Sort by title"),
    spec("srta", "", "Sort by artist"),
    spec("srtd", "", "Newest albums first"),
    spec("srtr", "", "Randomize albums"),
    spec("q", "", "Quit suz"),
];

pub fn parse(input: &str) -> Result<ParsedCommand, String> {
    use ParsedCommand as C;
    let input = input
        .trim()
        .strip_prefix(':')
        .unwrap_or(input.trim())
        .trim();
    let lower = input.to_ascii_lowercase();
    for prefix in ["serveruse", "serveradd", "severadd", "serverremove"] {
        if lower.starts_with(prefix) {
            let raw = &input[prefix.len()..];
            if !raw.starts_with(char::is_whitespace) {
                return Err(format!("usage: :{prefix} <name>"));
            }
            let name = raw.trim_start().to_owned();
            return Ok(match prefix {
                "serveruse" => C::ServerUse { name },
                "serveradd" | "severadd" => C::ServerAdd { name },
                _ => C::ServerRemove { name },
            });
        }
    }
    if lower.starts_with("connect") {
        let url = input
            .split_once(char::is_whitespace)
            .filter(|(cmd, _)| cmd.eq_ignore_ascii_case("connect"))
            .map(|(_, url)| url.trim())
            .filter(|url| !url.is_empty() && !url.contains(char::is_whitespace))
            .ok_or("usage: :connect <url>")?;
        return Ok(C::Connect {
            url: url.to_owned(),
        });
    }
    if let Some(n) = lower.strip_prefix('v') {
        let percent = n
            .parse::<u8>()
            .ok()
            .filter(|p| *p <= 100 && n.bytes().all(|b| b.is_ascii_digit()))
            .ok_or("usage: :v50 (0–100)")?;
        return Ok(C::Volume { percent });
    }
    if let Some(args) = lower.strip_prefix("shuffle") {
        let (target, mode) = match args.strip_prefix("library") {
            Some(rest) => (ShuffleTarget::Library, rest),
            None => (
                ShuffleTarget::Queue,
                args.strip_prefix("queue").unwrap_or(args),
            ),
        };
        let value = match mode {
            "" => None,
            "on" => Some(true),
            "off" => Some(false),
            _ => return Err("usage: :shuffle[queue|library][on|off]".into()),
        };
        return Ok(C::Shuffle { target, value });
    }
    Ok(match lower.as_str() {
        "bg" => C::Background,
        "gu" => C::AlbumTop,
        "gd" => C::AlbumBottom,
        "rpt" => C::CycleRepeat,
        "rptoff" => C::Repeat {
            mode: RepeatSetting::Off,
        },
        "rptone" => C::Repeat {
            mode: RepeatSetting::One,
        },
        "rptall" => C::Repeat {
            mode: RepeatSetting::All,
        },
        "reload" | "reloadsqlite" => C::Reload,
        "trant" => C::Transcode(true),
        "tranf" => C::Transcode(false),
        "server" | "servers" | "serverlist" => C::Servers,
        "updt" => C::Sync,
        "disconnect" => C::Disconnect,
        "n" => C::Next,
        "pl" => C::Prev,
        "pa" => C::Pause,
        "r" => C::Resume,
        "srtt" => C::Sort(LibrarySort::Title),
        "srta" => C::Sort(LibrarySort::Artist),
        "srtd" => C::Sort(LibrarySort::Date),
        "srtr" => C::Sort(LibrarySort::Random),
        "q" => C::Quit,
        _ => return Err("Unknown command".into()),
    })
}

pub struct Suggestion {
    pub display: String,
    pub detail: String,
    pub fill: String,
}
pub fn suggestions(input: &str) -> Vec<Suggestion> {
    let query = input.trim_start().to_ascii_lowercase();
    let mut rows: Vec<_> = COMMANDS
        .iter()
        .filter(|s| s.name.starts_with(&query))
        .map(|s| Suggestion {
            display: s.display_usage(),
            detail: s.summary.into(),
            fill: if s.usage.starts_with(' ') {
                format!("{} ", s.name)
            } else {
                s.name.to_owned()
            },
        })
        .collect();
    for (prefix, options) in [
        ("rpt", &["one", "all", "off"][..]),
        (
            "shuffle",
            &[
                "on",
                "off",
                "queueon",
                "queueoff",
                "libraryon",
                "libraryoff",
            ][..],
        ),
    ] {
        if query.starts_with(prefix) {
            for suffix in options {
                let fill = format!("{prefix}{suffix}");
                if fill.starts_with(&query) {
                    rows.push(Suggestion {
                        display: format!(":{fill}"),
                        detail: String::new(),
                        fill,
                    });
                }
            }
        }
    }
    rows.sort_by_key(|s| s.fill.trim() != query);
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn short_commands_only() {
        use ParsedCommand::*;
        for (line, expected) in [
            ("n", Next),
            ("pl", Prev),
            ("pa", Pause),
            ("r", Resume),
            ("trant", Transcode(true)),
            ("tranf", Transcode(false)),
            ("v50", Volume { percent: 50 }),
            ("reload", Reload),
            ("updt", Sync),
            (":updt", Sync),
            ("srtt", Sort(LibrarySort::Title)),
            ("srta", Sort(LibrarySort::Artist)),
            ("srtd", Sort(LibrarySort::Date)),
            ("srtr", Sort(LibrarySort::Random)),
            ("q", Quit),
            ("bg", Background),
            (":gu", AlbumTop),
            (":gd", AlbumBottom),
            ("rpt", CycleRepeat),
            (
                "rptone",
                Repeat {
                    mode: RepeatSetting::One,
                },
            ),
            (
                "shufflelibraryoff",
                Shuffle {
                    target: ShuffleTarget::Library,
                    value: Some(false),
                },
            ),
        ] {
            assert_eq!(parse(line), Ok(expected));
        }
        for gone in [
            "sync",
            "update",
            "search",
            "clear",
            "queue",
            "play",
            "playnext",
            "select",
            "next",
            "prev",
            "pause",
            "resume",
            "toggle",
            "stop",
            "seek 5",
            "volume 60",
            "vol 3",
            "sort title",
            "trans on",
            "v 50",
            "v101",
            "quit",
            "sortt",
            "repeat",
        ] {
            assert!(parse(gone).is_err(), "{gone}");
        }
        assert_eq!(suggestions("")[0].fill, "reload");
        assert_eq!(suggestions("r")[0].fill, "r");
        assert_eq!(suggestions("con")[0].fill, "connect ");
    }
    #[test]
    fn server_names_require_a_separator() {
        for cmd in ["serveradd", "serveruse", "serverremove"] {
            assert_eq!(suggestions(cmd)[0].fill, format!("{cmd} "));
            assert!(parse(&format!("{cmd}Work")).is_err());
            assert!(parse(&format!("{cmd} ")).is_err());
        }
        for cmd in ["serveradd", "severadd"] {
            assert_eq!(
                parse(&format!(":{cmd}  Home Music")),
                Ok(ParsedCommand::ServerAdd {
                    name: "Home Music".into()
                })
            );
        }
    }
    #[test]
    fn connect_accepts_only_a_url() {
        assert!(parse("connect a b c").is_err());
        assert!(parse("connect").is_err());
        assert!(!parse("serveradd Work").unwrap().record_in_history());
        assert!(!parse("connect localhost").unwrap().record_in_history());
        assert_eq!(
            parse("connect https://site/music"),
            Ok(ParsedCommand::Connect {
                url: "https://site/music".into()
            })
        );
        assert_eq!(
            parse("serveruse Home Music"),
            Ok(ParsedCommand::ServerUse {
                name: "Home Music".into()
            })
        );
    }
}
