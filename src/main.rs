#![forbid(unsafe_code)]

use std::sync::{mpsc, Arc};
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD, Engine};
use eukhe_tern::{
    app::{self, drain_events, handle_msg, initial_commands, now_ms, Key},
    media::{copy_image, Image},
    mobile::Phase,
    model::{App, Attachment, Msg},
    paste::{self, PasteController, Transition},
    rpc::{binary, interactive_resume, workspace, Rpc},
    upload::Uploads,
    view::{build_view_at, EDITOR_ID},
};
use tern_sdk::wire::{feature, Event, Font};
use tern_sdk::{Input, Options, Session, SurfaceOptions};

fn main() {
    if let Err(error) = run() {
        eprintln!("eukhe-tern: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flags = args.iter().take_while(|arg| arg.as_str() != "--");
    if flags.clone().any(|arg| arg == "--help" || arg == "-h") {
        print_help();
        return Ok(());
    }
    if flags.clone().any(|arg| arg == "--version" || arg == "-V") {
        println!("eukhe-tern {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    let cwd = workspace(&args)?;
    if interactive_resume(&args) {
        return fallback_tui(&args);
    }
    let options = Options::new()
        .app("eukhe-tern")
        .version(env!("CARGO_PKG_VERSION"))
        .feature(feature::EDIT)
        .feature(feature::UNDO)
        .feature(feature::SEND);
    let mut session =
        match Session::<Msg>::connect(options) {
            Ok(Some(session)) => session,
            Ok(None) | Err(_) if should_fallback() => return fallback_tui(&args),
            Ok(None) => return Err(
                "Tern Surface Protocol is not available here; run eukhe-tern inside a Tern pane"
                    .to_string(),
            ),
            Err(error) => return Err(format!("failed to connect to Tern: {error}")),
        };
    session
        .write_raw(paste::enable().as_bytes())
        .map_err(|error| error.to_string())?;
    let result = chat(&mut session, &args, App::new(cwd));
    let restore = session.write_raw(paste::disable().as_bytes());
    let close = session.close();
    result.and(
        restore
            .and(close)
            .map_err(|error| format!("Failed to close Tern: {error}")),
    )
}

fn start_rpc(args: &[String], waker: Option<tern_sdk::Waker>) -> Result<Rpc, String> {
    let mut rpc = Rpc::start(args, move || {
        if let Some(waker) = &waker {
            waker.wake();
        }
    })?;
    initial_commands(&mut rpc)?;
    Ok(rpc)
}

fn chat(session: &mut Session<Msg>, args: &[String], mut app: App) -> Result<(), String> {
    let mut rpc = start_rpc(args, session.waker())?;
    let mut options = SurfaceOptions::inline()
        .chat(true)
        .title("Eukhe")
        .role("eukhe.session")
        .closable(true);
    if session.caps().has_feature(feature::FONT) {
        options = options.font(Font::Sans);
    }
    let surface = session
        .open(options)
        .map_err(|error| format!("Failed to open chat: {error}"))?;
    if session.caps().has_feature(feature::STYLES) {
        session
            .stylesheet(surface, "theme", Some(eukhe_tern::theme::STYLESHEET))
            .map_err(|error| format!("Failed to install chat styles: {error}"))?;
    }
    let mut clipboard = Clipboard::new(session.waker());
    let mut transfer = None;
    session
        .render(
            surface,
            build_view_at(&app, session.caps(), Phase::Starting, now_ms()),
        )
        .map_err(|error| format!("failed to render: {error}"))?;
    app.dirty = false;
    session
        .focus(surface, Some(EDITOR_ID))
        .map_err(|error| format!("failed to focus editor: {error}"))?;
    let mut editor_focused = true;
    let poll = session
        .waker()
        .is_none()
        .then_some(Duration::from_millis(32));
    report_dir(session, std::path::Path::new(&app.cwd));
    let surface_id = session.surface_id(surface).to_string();
    loop {
        drain_events(&mut rpc, &mut app)?;
        clipboard.update(session, &mut app, transfer.take());
        let wants_editor_focus = app.overlay.is_none();
        if wants_editor_focus != editor_focused {
            editor_focused = wants_editor_focus;
            session
                .focus(surface, wants_editor_focus.then_some(EDITOR_ID))
                .map_err(|error| format!("failed to update focus: {error}"))?;
            app.dirty = true;
        }
        if app.dirty {
            preview_images(session, &mut app);
            let phase = if app.ready && rpc.history_loaded() {
                Phase::Running
            } else {
                Phase::Starting
            };
            session
                .render(
                    surface,
                    build_view_at(&app, session.caps(), phase, now_ms()),
                )
                .map_err(|error| format!("failed to render: {error}"))?;
            app.dirty = false;
        }
        if app.quit {
            break;
        }
        let timeout = poll.or_else(|| clipboard.controller.timeout());
        match session
            .next(timeout)
            .map_err(|error| format!("Tern connection failed: {error}"))?
        {
            Some(Input::Key(key)) if key.name == "paste" => {
                if let Some(text) = key.text {
                    clipboard.uploads.paste(&mut app, text);
                }
            }
            Some(Input::Key(key)) => app::handle_key(
                &mut rpc,
                &mut app,
                &Key {
                    name: &key.name,
                    text: key.text.as_deref(),
                    ctrl: key.ctrl,
                    shift: key.shift,
                    alt: key.alt,
                    meta: key.meta,
                },
            ),
            Some(Input::Msg(msg, _)) => {
                if let Some(attachment) = handle_msg(&mut rpc, &mut app, msg) {
                    if let Err(error) = clipboard.copy(session, attachment) {
                        app.set_note(error);
                    }
                }
            }
            Some(Input::Event(Event::Edit(edit))) => {
                if app.overlay.is_none() && edit.id == EDITOR_ID {
                    app::apply_native_edit(&mut app, &edit);
                }
            }
            Some(Input::Event(Event::Undo(undo))) => {
                if app.overlay.is_none() && undo.id == EDITOR_ID {
                    app::undo_draft(&mut app);
                }
            }
            Some(Input::Event(Event::Send(send))) => {
                if app.overlay.is_none() && send.id == EDITOR_ID {
                    app::submit_text(&mut rpc, &mut app, send.text);
                }
            }
            Some(Input::Event(Event::Action(action))) => {
                if action.act == "session.move" {
                    if let Some(dir) = action.value.as_ref().and_then(|value| value.as_str()) {
                        if move_backend(args, &mut rpc, &mut app, dir, session.waker()) {
                            report_dir(session, std::path::Path::new(&app.cwd));
                        }
                    }
                }
            }
            Some(Input::Event(Event::Toggle(toggle))) => {
                if toggle.sf.as_deref().is_none_or(|sf| sf == surface_id) {
                    let key = toggle.key.as_ref().and_then(|value| value.as_str());
                    if let Some(key) = key.filter(|key| toggle.id == format!("main.{key}")) {
                        let collapsed = toggle.open.map_or(toggle.collapsed, |open| !open);
                        app.set_tool_collapsed(key, collapsed);
                    }
                }
            }
            Some(Input::Event(Event::Gone(gone))) => {
                if gone.sf.as_deref() == Some(surface_id.as_str())
                    || gone.ids.iter().any(|id| id == &surface_id)
                {
                    break;
                }
                app.dirty = true;
            }
            Some(Input::Event(Event::Error(error))) => {
                app.set_note(format!("Tern: {}", error.msg));
            }
            Some(Input::Event(
                Event::Resize(_) | Event::Theme(_) | Event::Motion(_) | Event::Features(_),
            )) => {
                app.dirty = true;
            }
            Some(Input::Event(_)) | None => {}
            Some(Input::Clipboard(bytes)) => transfer = clipboard.feed(&mut app, &bytes),
        }
    }
    Ok(())
}

fn should_fallback() -> bool {
    std::env::var("EUKHE_TERN_ACTIVE").is_ok_and(|value| value == "1")
        || std::env::var("TERM_PROGRAM").is_ok_and(|value| value.eq_ignore_ascii_case("tern"))
        || ["TERN_EXE", "TERN_LENSES", "TERN_COMPLETE", "TERN_ACP"]
            .iter()
            .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
}

fn fallback_tui(args: &[String]) -> Result<(), String> {
    let mut command = std::process::Command::new(binary());
    command.args(args).env("TERN_TSP", "0");
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        let error = command.exec();
        Err(format!("failed to start eukhe: {error}"))
    }
    #[cfg(not(unix))]
    {
        let status = command
            .status()
            .map_err(|error| format!("failed to start eukhe: {error}"))?;
        std::process::exit(status.code().unwrap_or(1));
    }
}

fn report_dir(session: &mut Session<Msg>, dir: &std::path::Path) {
    let Some(text) = dir.to_str() else {
        return;
    };
    let normalized = if text.starts_with('/') {
        text.to_string()
    } else {
        format!("/{}", text.replace('\\', "/"))
    };
    let mut url = String::from("file://");
    for byte in normalized.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'.' | b'_' | b'~' => {
                url.push(byte as char);
            }
            other => url.push_str(&format!("%{other:02X}")),
        }
    }
    let _ = session.write_raw(format!("\x1b]7;{url}\x07").as_bytes());
}

fn move_backend(
    args: &[String],
    rpc: &mut Rpc,
    app: &mut App,
    dir: &str,
    waker: Option<tern_sdk::Waker>,
) -> bool {
    if app.streaming || app.sending() || app.pasting {
        app.set_note("Finish this turn before moving the session".into());
        return false;
    }
    let resume = app.session_file.as_deref();
    let moved_args = args_for_move(args, dir, resume);
    let cwd = match workspace(&moved_args) {
        Ok(cwd) if cwd == app.cwd => return false,
        Ok(cwd) => cwd,
        Err(error) => {
            app.set_note(error);
            return false;
        }
    };
    let next = match start_rpc(&moved_args, waker) {
        Ok(next) => next,
        Err(error) => {
            app.set_note(error);
            return false;
        }
    };
    *rpc = next;
    app.apply_move(cwd, resume.is_none());
    true
}

fn args_for_move(args: &[String], dir: &str, resume: Option<&str>) -> Vec<String> {
    let split = args
        .iter()
        .position(|arg| arg == "--")
        .unwrap_or(args.len());
    let (flags, tail) = args.split_at(split);
    let mut moved = Vec::with_capacity(args.len() + 4);
    let mut iter = flags.iter().peekable();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--cwd" => {
                iter.next();
            }
            "--resume" | "-r" | "--fork" => {
                if iter.peek().is_some_and(|next| !next.starts_with('-')) {
                    iter.next();
                }
            }
            "--continue" | "-c" => {}
            _ if arg.starts_with("--cwd=")
                || arg.starts_with("--resume=")
                || arg.starts_with("--fork=") => {}
            _ => moved.push(arg.clone()),
        }
    }
    if let Some(path) = resume {
        moved.push("--resume".into());
        moved.push(path.into());
    }
    moved.push("--cwd".into());
    moved.push(dir.into());
    moved.extend_from_slice(tail);
    moved
}

struct Clipboard {
    controller: PasteController,
    uploads: Uploads,
    copying: Option<mpsc::Receiver<Result<(), String>>>,
}

impl Clipboard {
    fn new(wake: Option<tern_sdk::Waker>) -> Self {
        Self {
            controller: PasteController::new(),
            uploads: Uploads::new(move || {
                if let Some(wake) = &wake {
                    wake.wake();
                }
            }),
            copying: None,
        }
    }

    fn update(&mut self, session: &mut Session<Msg>, app: &mut App, mut step: Option<Transition>) {
        if let Some(copying) = &self.copying {
            let result = match copying.try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some(Err("Clipboard worker exited".into()))
                }
                Err(mpsc::TryRecvError::Empty) => None,
            };
            if let Some(result) = result {
                self.copying = None;
                app.set_note(result.err().unwrap_or_else(|| "Image copied".into()));
            }
        }
        self.uploads.drain(app);
        self.controller.expire();
        while let Some(transition) = step.take().or_else(|| self.controller.next_ready()) {
            match transition {
                Transition::Ignored => {}
                Transition::Read(request) => {
                    if let Err(error) = session.write_raw(request.as_bytes()) {
                        self.controller = PasteController::new();
                        app.set_note(format!("Clipboard read failed: {error}"));
                    }
                }
                Transition::Failed(error) => app.set_note(error.to_string()),
                Transition::Done { mime, bytes } if mime.starts_with("image/") => {
                    match Image::from_bytes(bytes) {
                        Ok(image) if image.mime == mime => self.uploads.image(app, image),
                        Ok(_) => app
                            .set_note("Clipboard image does not match the advertised type".into()),
                        Err(error) => app.set_note(error),
                    }
                }
                Transition::Done { bytes, .. } => match String::from_utf8(bytes) {
                    Ok(text) => self.uploads.paste(app, text),
                    Err(_) => app.set_note("Clipboard text is not UTF-8".into()),
                },
            }
        }
        let active = self.controller.is_reading() || self.uploads.busy();
        app.dirty |= active != app.pasting;
        app.pasting = active;
    }

    fn copy(&mut self, session: &mut Session<Msg>, item: &Attachment) -> Result<(), String> {
        if self.copying.is_some() {
            return Err("An image is already being copied".into());
        }
        match item {
            Attachment::Image { image, .. } => {
                let image = Arc::clone(image);
                let wake = session.waker();
                let (tx, rx) = mpsc::sync_channel(1);
                std::thread::Builder::new()
                    .spawn(move || {
                        let _ = tx.send(copy_image(&image));
                        if let Some(wake) = wake {
                            wake.wake();
                        }
                    })
                    .map_err(|error| format!("Cannot start clipboard transfer: {error}"))?;
                self.copying = Some(rx);
                Ok(())
            }
            Attachment::TextChip { text } => {
                copy_text(session, text).map_err(|error| format!("Clipboard write failed: {error}"))
            }
        }
    }

    fn feed(&mut self, app: &mut App, bytes: &[u8]) -> Option<Transition> {
        if bytes.starts_with(b"type=write:") {
            if bytes
                .split(|&byte| byte == b':')
                .any(|field| field == b"status=DONE")
            {
                app.set_note("Copied to clipboard".into());
            } else {
                app.set_note("Tern declined the clipboard write".into());
            }
            return None;
        }
        Some(self.controller.feed(bytes))
    }
}

fn preview_images(session: &mut Session<Msg>, app: &mut App) {
    let caps = session.caps();
    let can_preview =
        caps.has_feature(feature::BLOBS) && (caps.has_kind("image") || caps.has_kind("attachment"));
    let mut preview_error = None;
    let mut preview = |image: &Image| {
        if !can_preview
            || image.bytes.len() > eukhe_tern::media::MAX_PREVIEW_BYTES
            || image.width.max(image.height) > 4096
        {
            return None;
        }
        match session.blob(image.bytes.clone(), Some(image.mime)) {
            Ok(id) => Some(id),
            Err(error) => {
                preview_error = Some(error);
                None
            }
        }
    };
    app.prepare_reply_previews(&mut preview);
    for item in &mut app.attachments {
        if let Attachment::Image {
            image,
            blob: blob @ None,
        } = item
        {
            *blob = preview(image);
        }
    }
    if let Some(error) = preview_error {
        app.set_note(format!("Image preview unavailable: {error}"));
    }
}

fn copy_text(session: &mut Session<Msg>, text: &str) -> Result<(), tern_sdk::Error> {
    session.write_raw(b"\x1b]5522;type=write:id=eukhe\x1b\\")?;
    let mut packet = format!(
        "\x1b]5522;type=wdata:mime={};",
        STANDARD.encode("text/plain")
    );
    let header = packet.len();
    for chunk in text.as_bytes().chunks(3072) {
        packet.truncate(header);
        STANDARD.encode_string(chunk, &mut packet);
        packet.push_str("\x1b\\");
        session.write_raw(packet.as_bytes())?;
    }
    session.write_raw(b"\x1b]5522;type=wdata\x1b\\")
}

fn print_help() {
    println!("{}", env!("CARGO_PKG_DESCRIPTION"));
    println!("usage: eukhe-tern [EUKHE ARGS...]");
    println!("Run inside a Tern pane. Arguments are passed to `eukhe --mode rpc`.");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn move_retargets_only_the_active_session_and_preserves_literal_arguments() {
        let args = [
            "--cwd",
            "old",
            "-c",
            "--resume=old",
            "--fork",
            "earlier",
            "--model",
            "custom",
            "--",
            "--cwd",
            "literal",
        ]
        .map(String::from);
        assert_eq!(
            args_for_move(&args, "next", Some("current")),
            [
                "--model", "custom", "--resume", "current", "--cwd", "next", "--", "--cwd",
                "literal"
            ]
        );
        let scratch = ["--no-session", "--cwd=old"].map(String::from);
        assert_eq!(
            args_for_move(&scratch, "next", None),
            ["--no-session", "--cwd", "next"]
        );
    }
}
