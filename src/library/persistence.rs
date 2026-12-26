use crate::db::Db;
use crate::model::SavedQueueItem;
use std::collections::BTreeMap;
use std::sync::mpsc;
use tokio::sync::oneshot;

type Settings = BTreeMap<&'static str, Option<String>>;

enum Write {
    Settings(Settings),
    Queue(i64, Vec<SavedQueueItem>),
    Flush(oneshot::Sender<()>),
}

pub struct Persistence(mpsc::Sender<Write>);

impl Persistence {
    pub fn new(db: Db) -> Self {
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("suz-settings".into())
            .spawn(move || {
                while let Ok(first) = rx.recv() {
                    let mut settings = Settings::new();
                    let mut queues = BTreeMap::new();
                    let mut flush = Vec::new();
                    for write in std::iter::once(first).chain(rx.try_iter()) {
                        match write {
                            Write::Settings(values) => settings.extend(values),
                            Write::Queue(server, albums) => {
                                queues.insert(server, albums);
                            }
                            Write::Flush(done) => flush.push(done),
                        }
                    }
                    for (server, albums) in queues {
                        if let Err(err) = db.save_queue(server, &albums) {
                            log::warn!("could not save queue: {err}");
                        }
                    }
                    if !settings.is_empty() {
                        if let Err(err) = db.save_settings(settings) {
                            log::warn!("could not save playback settings: {err}");
                        }
                    }
                    for done in flush {
                        let _ = done.send(());
                    }
                }
            })
            .expect("starting playback settings worker");
        Self(tx)
    }

    pub fn settings(&self, values: impl IntoIterator<Item = (&'static str, Option<String>)>) {
        let _ = self.0.send(Write::Settings(values.into_iter().collect()));
    }

    pub fn queue(&self, server: i64, albums: Vec<SavedQueueItem>) {
        let _ = self.0.send(Write::Queue(server, albums));
    }

    pub fn flush(&self) -> oneshot::Receiver<()> {
        let (tx, rx) = oneshot::channel();
        let _ = self.0.send(Write::Flush(tx));
        rx
    }
}
