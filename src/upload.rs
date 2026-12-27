use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{mpsc, Arc};
use std::thread;

use crate::app;
use crate::media::{self, Image};
use crate::model::App;

const MAX_PENDING: usize = 4;
const NO_PATHS: &str = "Enter one or more local image paths first";

type Images = Result<Option<Vec<Image>>, String>;
type Wake = Arc<dyn Fn() + Send + Sync>;

pub struct Uploads {
    pending: VecDeque<(Target, Read)>,
    wake: Wake,
}

enum Target {
    Paste(String),
    Convert(String),
    Attach,
}

enum Read {
    Ready(Images),
    Pending(mpsc::Receiver<Images>),
}

impl Uploads {
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            pending: VecDeque::new(),
            wake: Arc::new(wake),
        }
    }

    pub fn busy(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn paste(&mut self, app: &mut App, text: String) {
        if app.overlay.is_some() {
            return app::paste_text(app, text);
        }
        self.submit(app, |uploads, app| {
            let read = match media::image_paths(&text) {
                Some(paths) => uploads.files(app, paths),
                None => Read::Ready(Ok(None)),
            };
            (Target::Paste(text), read)
        });
    }

    pub fn image(&mut self, app: &mut App, image: Image) {
        self.submit(app, |_, _| {
            (Target::Attach, Read::Ready(Ok(Some(vec![image]))))
        });
    }

    pub fn clipboard(&mut self, app: &mut App) {
        self.submit(app, |uploads, _| {
            let read = uploads.start(|| media::clipboard_image().map(|image| Some(vec![image])));
            (Target::Attach, read)
        });
    }

    pub fn convert(&mut self, app: &mut App) {
        let Some(paths) = media::image_paths(app.draft.text()) else {
            app.set_note(NO_PATHS.into());
            return;
        };
        self.submit(app, |uploads, app| {
            (
                Target::Convert(app.draft.text().to_owned()),
                uploads.files(app, paths),
            )
        });
    }

    fn files(&self, app: &App, paths: Vec<PathBuf>) -> Read {
        let cwd = PathBuf::from(&app.cwd);
        self.start(move || media::read_images(&paths, &cwd))
    }

    fn start(&self, read: impl FnOnce() -> Images + Send + 'static) -> Read {
        let (tx, rx) = mpsc::sync_channel(1);
        let wake = Arc::clone(&self.wake);
        match thread::Builder::new().spawn(move || {
            let _notify = Notify(wake);
            let sender = tx;
            let _ = sender.send(read());
        }) {
            Ok(_) => Read::Pending(rx),
            Err(error) => Read::Ready(Err(format!("Cannot start image transfer: {error}"))),
        }
    }

    fn submit(&mut self, app: &mut App, prepare: impl FnOnce(&Self, &App) -> (Target, Read)) {
        if self.pending.len() == MAX_PENDING {
            app.set_note("Paste queue full. Wait for the current transfers and try again.".into());
            return;
        }
        let (target, read) = prepare(self, app);
        if !self.busy() {
            if let Read::Ready(result) = read {
                return target.apply(app, result);
            }
        }
        self.pending.push_back((target, read));
        app.pasting = true;
        app.dirty = true;
    }

    pub fn drain(&mut self, app: &mut App) {
        while let Some((target, read)) = self.pending.pop_front() {
            let result = match read {
                Read::Ready(result) => result,
                Read::Pending(rx) => match rx.try_recv() {
                    Ok(result) => result,
                    Err(mpsc::TryRecvError::Empty) => {
                        self.pending.push_front((target, Read::Pending(rx)));
                        break;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        Err("Image transfer worker exited".into())
                    }
                },
            };
            let note = app.note.take();
            target.apply(app, result);
            if app.note.is_none() {
                app.note = note;
            }
            app.pasting = self.busy();
            app.dirty = true;
        }
    }
}

struct Notify(Wake);

impl Drop for Notify {
    fn drop(&mut self) {
        (self.0)();
    }
}

impl Target {
    fn apply(self, app: &mut App, result: Images) {
        if let Self::Convert(snapshot) = &self {
            if app.draft.text() != snapshot {
                app.set_note("Draft changed. Image conversion canceled.".into());
                return;
            }
        }
        let result = match result {
            Ok(Some(images)) => app::attach_images(app, images),
            Ok(None) => match self {
                Self::Paste(text) => return app::paste_text(app, text),
                Self::Convert(_) | Self::Attach => Err(NO_PATHS.into()),
            },
            Err(error) => Err(error),
        };
        match result {
            Ok(()) => {
                if let Self::Convert(_) = self {
                    app.draft.clear();
                    app.completion = None;
                }
            }
            Err(error) => {
                if let Self::Paste(text) = self {
                    app::paste_text(app, text);
                }
                app.set_note(error);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Attachment;

    fn image() -> Result<Image, String> {
        Image::from_bytes(b"RIFF\x12\0\0\0WEBPVP8L\x06\0\0\0\x2f\x1f\xc3\x95\0\0".into())
    }

    #[test]
    fn ready_pastes_wait_for_the_first_read_and_overflow_is_visible() -> Result<(), String> {
        let mut uploads = Uploads::new(|| {});
        let mut app = App::new(String::new());
        let (first, rx) = mpsc::sync_channel(1);
        uploads.submit(&mut app, |_, _| {
            (Target::Paste("a.png".into()), Read::Pending(rx))
        });
        uploads.paste(&mut app, "long".repeat(300));
        uploads.image(&mut app, image()?);
        uploads.paste(&mut app, " tail".into());
        uploads.paste(&mut app, "rejected".into());
        uploads.drain(&mut app);
        assert!(app.pasting && app.attachments.is_empty() && app.draft.is_empty());
        first.send(Ok(None)).map_err(|e| e.to_string())?;
        uploads.drain(&mut app);
        assert!(!app.pasting);
        assert_eq!(app.draft.text(), "a.png tail");
        assert!(
            matches!(&app.attachments[..], [Attachment::TextChip { text }, Attachment::Image { .. }] if text == &"long".repeat(300))
        );
        assert!(app
            .note
            .as_deref()
            .is_some_and(|note| note.contains("queue full")));
        Ok(())
    }

    #[test]
    fn conversion_never_overwrites_typing_or_attaches_stale_images() -> Result<(), String> {
        let mut app = App::new(String::new());
        app.draft.insert("a.png");
        let target = Target::Convert(app.draft.text().into());
        app.draft.insert(" and more");
        target.apply(&mut app, Ok(Some(vec![image()?])));
        assert_eq!(app.draft.text(), "a.png and more");
        assert!(app.attachments.is_empty() && app.note.is_some());
        Ok(())
    }

    #[test]
    fn disconnected_file_read_keeps_literal_text_and_releases_the_queue() {
        let mut uploads = Uploads::new(|| {});
        let mut app = App::new(String::new());
        let (sender, rx) = mpsc::sync_channel(1);
        uploads.submit(&mut app, |_, _| {
            (Target::Paste("a.png".into()), Read::Pending(rx))
        });
        uploads.paste(&mut app, " b".into());
        drop(sender);
        uploads.drain(&mut app);
        assert_eq!(app.draft.text(), "a.png b");
        assert!(app.note.is_some() && !app.pasting);
    }
}
