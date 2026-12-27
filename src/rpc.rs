use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Map, Value};

pub(crate) enum PickerRequest {
    Model {
        selector: String,
        level: Option<String>,
    },
    Thinking,
    State,
}

pub struct Rpc {
    stdin: Option<BufWriter<ChildStdin>>,
    backend: Arc<Backend>,
    events: Receiver<Result<String, String>>,
    next_id: u64,
    pub(crate) picker: Option<(String, PickerRequest)>,
    pub(crate) catalog_request: Option<String>,
    pub(crate) history_request: Option<String>,
    pub(crate) new_session: Option<String>,
}

struct Backend(Mutex<Process>);

struct Process {
    child: Child,
    stderr: VecDeque<u8>,
    drained: bool,
}

impl Backend {
    fn lock(&self) -> MutexGuard<'_, Process> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn drain(&self, mut stderr: impl Read) {
        let mut chunk = [0; 4096];
        loop {
            match stderr.read(&mut chunk) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let tail = &mut self.lock().stderr;
                    let excess = (tail.len() + n).saturating_sub(chunk.len());
                    tail.drain(..excess);
                    tail.extend(&chunk[..n]);
                }
            }
        }
        self.lock().drained = true;
    }

    fn failure(&self, mut message: String) -> String {
        let deadline = Instant::now() + Duration::from_millis(100);
        loop {
            let mut process = self.lock();
            let status = process.child.try_wait();
            if (process.drained && !matches!(status, Ok(None))) || Instant::now() >= deadline {
                if let Ok(Some(status)) = status {
                    message.push_str(&format!(" ({status})"));
                }
                let text = String::from_utf8_lossy(process.stderr.make_contiguous());
                let mut chars = text.trim().chars().peekable();
                let mut separator = ": ";
                while let Some(ch) = chars.next() {
                    if ch == '\x1b' && chars.next_if_eq(&'[').is_some() {
                        chars.find(|ch| ('@'..='~').contains(ch));
                    } else if ch.is_control() || ch.is_whitespace() {
                        if separator.is_empty() {
                            separator = " ";
                        }
                    } else {
                        message.push_str(separator);
                        message.push(ch);
                        separator = "";
                    }
                }
                return message;
            }
            drop(process);
            thread::sleep(Duration::from_millis(5));
        }
    }
}

#[cfg(unix)]
struct Pipe<'a, T> {
    reader: T,
    backend: &'a Backend,
    next_check: Instant,
    remaining: Option<usize>,
}

#[cfg(unix)]
impl<'a, T> Pipe<'a, T> {
    fn new(reader: T, backend: &'a Backend) -> Self {
        Self {
            reader,
            backend,
            next_check: Instant::now(),
            remaining: None,
        }
    }
}

#[cfg(unix)]
impl<T: Read + std::os::fd::AsFd> Read for Pipe<'_, T> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        use rustix::event::{poll, PollFd, PollFlags, Timespec};

        const INTERVAL: Duration = Duration::from_millis(200);
        loop {
            if let Some(remaining) = &mut self.remaining {
                let limit = buf.len().min(*remaining);
                if limit == 0 {
                    return Ok(0);
                }
                let n = self.reader.read(&mut buf[..limit])?;
                *remaining -= n;
                return Ok(n);
            }
            let now = Instant::now();
            if now >= self.next_check {
                if self.backend.lock().child.try_wait()?.is_some() {
                    self.remaining = Some(rustix::io::ioctl_fionread(&self.reader)? as usize);
                    continue;
                }
                self.next_check = now + INTERVAL;
            }
            let timeout = Timespec::try_from(self.next_check - now).map_err(io::Error::other)?;
            let mut fds = [PollFd::new(&self.reader, PollFlags::IN)];
            if poll(&mut fds, Some(&timeout))? != 0 {
                return self.reader.read(buf);
            }
        }
    }
}

pub fn binary() -> String {
    std::env::var("EUKHE_BIN")
        .ok()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "eukhe".into())
}

pub fn interactive_resume(args: &[String]) -> bool {
    let mut flags = args
        .iter()
        .map(String::as_str)
        .take_while(|arg| *arg != "--")
        .peekable();
    let mut bare = false;
    while let Some(arg) = flags.next() {
        match arg {
            "--resume" | "-r" => {
                bare = flags
                    .peek()
                    .is_none_or(|value| value.is_empty() || value.starts_with('-'))
            }
            _ if arg.starts_with("--resume=") => bare = arg == "--resume=",
            _ => {}
        }
    }
    bare
}

pub fn workspace(args: &[String]) -> Result<String, String> {
    let mut args = args.iter();
    let mut cwd = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--" => break,
            "--cwd" => cwd = Some(args.next().ok_or("--cwd needs a directory")?.as_str()),
            "--mode" | "--print" | "-p" => {
                return Err(format!("{arg} is not available in a chat pane"))
            }
            _ if arg.starts_with("--mode=") => return Err("a chat pane requires RPC mode".into()),
            _ => {
                if let Some(dir) = arg.strip_prefix("--cwd=") {
                    cwd = Some(dir);
                }
            }
        }
    }
    let path = cwd
        .map_or_else(std::env::current_dir, |dir| {
            PathBuf::from(dir).canonicalize()
        })
        .map_err(|error| format!("cannot open workspace: {error}"))?;
    if !path.is_dir() {
        return Err(format!("not a directory: {}", path.display()));
    }
    path.into_os_string()
        .into_string()
        .map_err(|_| "workspace path is not UTF-8".into())
}

#[derive(Serialize)]
struct Request<'a, T> {
    id: &'a str,
    #[serde(rename = "type")]
    command: &'a str,
    #[serde(flatten)]
    payload: T,
}

impl Rpc {
    pub fn start(args: &[String], wake: impl Fn() + Send + 'static) -> Result<Self, String> {
        let mut command = Command::new(binary());
        command.args(["--mode", "rpc"]).args(args);
        Self::spawn(command, wake)
    }

    pub(crate) fn spawn(
        mut command: Command,
        wake: impl Fn() + Send + 'static,
    ) -> Result<Self, String> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| format!("failed to start eukhe: {error}"))?;
        let stdin = child.stdin.take().ok_or("eukhe stdin unavailable")?;
        let stdout = child.stdout.take().ok_or("eukhe stdout unavailable")?;
        let stderr = child.stderr.take().ok_or("eukhe stderr unavailable")?;
        let backend = Arc::new(Backend(Mutex::new(Process {
            child,
            stderr: VecDeque::new(),
            drained: false,
        })));
        let diagnostics = Arc::clone(&backend);
        thread::spawn(move || {
            #[cfg(unix)]
            let stderr = Pipe::new(stderr, &diagnostics);
            diagnostics.drain(stderr);
        });
        let (tx, events) = mpsc::sync_channel(32);
        let reader = Arc::clone(&backend);
        thread::spawn(move || {
            let mut trace = std::env::var_os("EUKHE_TERN_TRACE").and_then(|path| {
                let mut options = std::fs::OpenOptions::new();
                #[cfg(unix)]
                options.mode(0o600);
                options.create(true).append(true).open(path).ok()
            });
            #[cfg(unix)]
            let stdout = Pipe::new(stdout, &reader);
            let mut lines = BufReader::new(stdout).lines();
            loop {
                let line = match lines.next() {
                    Some(Ok(line)) => {
                        if trace
                            .as_mut()
                            .is_some_and(|file| writeln!(file, "{line}").is_err())
                        {
                            trace = None;
                        }
                        Ok(line)
                    }
                    Some(Err(error)) => {
                        Err(reader.failure(format!("eukhe RPC read failed: {error}")))
                    }
                    None => Err(reader.failure("eukhe backend disconnected".into())),
                };
                let disconnected = line.is_err();
                if tx.send(line).is_err() {
                    return;
                }
                wake();
                if disconnected {
                    return;
                }
            }
        });
        Ok(Self {
            stdin: Some(BufWriter::new(stdin)),
            backend,
            events,
            next_id: 0,
            picker: None,
            catalog_request: None,
            history_request: None,
            new_session: None,
        })
    }

    pub fn history_loaded(&self) -> bool {
        self.history_request.is_none() && self.new_session.is_none()
    }

    pub(crate) fn events(&self) -> &Receiver<Result<String, String>> {
        &self.events
    }

    pub fn send(&mut self, command: &str, payload: Map<String, Value>) -> Result<(), String> {
        self.request(command, payload).map(drop)
    }

    pub(crate) fn request(
        &mut self,
        command: &str,
        payload: impl Serialize,
    ) -> Result<String, String> {
        self.next_id += 1;
        let id = format!("ui-{}", self.next_id);
        let stdin = self.stdin.as_mut().ok_or("eukhe RPC input closed")?;
        let envelope = Request {
            id: &id,
            command,
            payload,
        };
        let result = serde_json::to_writer(&mut *stdin, &envelope)
            .map_err(std::io::Error::from)
            .and_then(|()| stdin.write_all(b"\n"))
            .and_then(|()| stdin.flush());
        if let Err(error) = result {
            drop(self.stdin.take().map(BufWriter::into_parts));
            return Err(self
                .backend
                .failure(format!("eukhe rpc write failed: {error}")));
        }
        Ok(id)
    }

    pub fn send_simple(&mut self, command: &str) -> Result<(), String> {
        self.send(command, Map::new())
    }
}

impl Drop for Rpc {
    fn drop(&mut self) {
        self.stdin.take();
        let deadline = Instant::now() + Duration::from_millis(500);
        while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
            match self.backend.lock().child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) => {}
                Err(_) => break,
            }
            let interval = remaining.min(Duration::from_millis(10));
            if matches!(
                self.events.recv_timeout(interval),
                Err(mpsc::RecvTimeoutError::Disconnected)
            ) {
                thread::sleep(interval);
            }
        }
        let child = &mut self.backend.lock().child;
        let _ = child.kill();
        let _ = child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_bare_resume_needs_the_interactive_session_browser() {
        for (args, bare) in [
            ("--resume", true),
            ("--resume --cwd path", true),
            ("--resume=", true),
            ("-r id", false),
            ("--resume=/saved/session", false),
            ("--resume --resume=selected", false),
            ("-- --resume", false),
        ] {
            let args = args
                .split_whitespace()
                .map(str::to_owned)
                .collect::<Vec<_>>();
            assert_eq!(interactive_resume(&args), bare, "{args:?}");
        }
    }
}
