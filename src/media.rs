use std::env;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

pub const MAX_IMAGE_BYTES: usize = 50 * 1024 * 1024;
pub const MAX_PREVIEW_BYTES: usize = 16 * 1024 * 1024;
const TOO_LARGE: &str = "Image paste exceeds 50 MiB";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub bytes: Vec<u8>,
    pub mime: &'static str,
    pub width: u32,
    pub height: u32,
}

impl Image {
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, String> {
        let (mime, width, height) = Self::inspect(&bytes)?;
        Ok(Self {
            bytes,
            mime,
            width,
            height,
        })
    }

    fn inspect(bytes: &[u8]) -> Result<(&'static str, u32, u32), String> {
        if bytes.len() > MAX_IMAGE_BYTES {
            return Err(TOO_LARGE.into());
        }
        let (mime, dimensions) = match bytes {
            [0x89, b'P', b'N', b'G', ..] => ("image/png", png(bytes)),
            [0xff, 0xd8, ..] => ("image/jpeg", jpeg(&bytes[2..])),
            [b'R', b'I', b'F', b'F', ..] => ("image/webp", webp(&bytes[4..])),
            [b'G', b'I', b'F', b'8', b'7' | b'9', b'a', ..] => ("image/gif", gif(&bytes[6..])),
            _ => return Err("Expected a PNG, JPEG, WebP or GIF image".into()),
        };
        let (width, height) = dimensions.ok_or("Invalid or incomplete image")?;
        if width.min(height) == 0
            || width.max(height) > 65535
            || u64::from(width) * u64::from(height) > 100_000_000
        {
            return Err("Invalid or excessive image dimensions".into());
        }
        Ok((mime, width, height))
    }
}

fn png(bytes: &[u8]) -> Option<(u32, u32)> {
    let (header, mut chunks) = bytes
        .strip_prefix(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR")?
        .strip_suffix(b"\0\0\0\0IEND\xaeB`\x82")?
        .split_first_chunk::<17>()?;
    if !matches!(
        (header[8], header[9]),
        (1 | 2 | 4 | 8 | 16, 0) | (1 | 2 | 4 | 8, 3) | (8 | 16, 2 | 4 | 6)
    ) || !matches!(header[10..13], [0, 0, 0 | 1])
    {
        return None;
    }
    let mut image_data = false;
    while !chunks.is_empty() {
        let (size, chunk) = chunks.split_first_chunk::<4>()?;
        let (kind, body) = chunk.split_first_chunk::<4>()?;
        let len = u32::from_be_bytes(*size) as usize;
        image_data |= kind == b"IDAT" && len != 0;
        chunks = body.get(len..)?.get(4..)?;
    }
    image_data.then_some((
        u32::from_be_bytes(*header.first_chunk()?),
        u32::from_be_bytes(*header[4..].first_chunk()?),
    ))
}

fn gif(bytes: &[u8]) -> Option<(u32, u32)> {
    let (screen, mut blocks) = bytes.strip_suffix(b";")?.split_first_chunk::<7>()?;
    let palette = |flags: u8| {
        if flags & 0x80 == 0 {
            0
        } else {
            6 << (flags & 7)
        }
    };
    blocks = blocks.get(palette(screen[4])..)?;
    let mut image_data = false;
    while let Some((&kind, rest)) = blocks.split_first() {
        blocks = match kind {
            0x21 => rest.get(1..)?,
            0x2c => {
                let (frame, data) = rest.split_first_chunk::<9>()?;
                let data = data.get(palette(frame[8])..)?;
                if !matches!(data, [2..=8, 1..=u8::MAX, ..]) {
                    return None;
                }
                image_data = true;
                &data[1..]
            }
            _ => return None,
        };
        loop {
            let (&len, rest) = blocks.split_first()?;
            blocks = rest.get(usize::from(len)..)?;
            if len == 0 {
                break;
            }
        }
    }
    image_data.then_some((
        u16::from_le_bytes([screen[0], screen[1]]).into(),
        u16::from_le_bytes([screen[2], screen[3]]).into(),
    ))
}

fn jpeg(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut segments = bytes.strip_suffix(b"\xff\xd9")?;
    let mut dimensions = None;
    while let [0xff, marker, rest @ ..] = segments {
        if *marker == 0xff {
            segments = &segments[1..];
            continue;
        }
        let len = usize::from(u16::from_be_bytes(*rest.first_chunk()?));
        let (segment, next) = rest.split_at_checked(len)?;
        match *marker {
            0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf => {
                let [_, _, _, h, l, w, r, channels, ..] = segment else {
                    return None;
                };
                if *channels == 0 || len != 8 + 3 * usize::from(*channels) {
                    return None;
                }
                dimensions = Some((
                    u16::from_be_bytes([*w, *r]).into(),
                    u16::from_be_bytes([*h, *l]).into(),
                ));
            }
            0xda if len >= 8 && !next.is_empty() => return dimensions,
            0x00 | 0xd0..=0xda => return None,
            _ if len < 2 => return None,
            _ => {}
        }
        segments = next;
    }
    None
}

fn webp(bytes: &[u8]) -> Option<(u32, u32)> {
    let (size, body) = bytes.split_first_chunk::<4>()?;
    if u32::from_le_bytes(*size) as usize != body.len() {
        return None;
    }
    let mut chunks = body.strip_prefix(b"WEBP")?;
    let mut canvas = None;
    while !chunks.is_empty() {
        let (tag, rest) = chunks.split_first_chunk::<4>()?;
        let (size, rest) = rest.split_first_chunk::<4>()?;
        let len = u32::from_le_bytes(*size) as usize;
        let (data, rest) = rest.split_at_checked(len)?;
        chunks = rest.get(len & 1..)?;
        let frame = match (tag, data) {
            (b"VP8X", [_, 0, 0, 0, a, b, c, d, e, f]) if canvas.is_none() => {
                canvas = Some((
                    1 + u32::from_le_bytes([*a, *b, *c, 0]),
                    1 + u32::from_le_bytes([*d, *e, *f, 0]),
                ));
                continue;
            }
            (b"VP8L", [0x2f, bits @ ..]) if bits.len() > 4 => {
                let bits = u32::from_le_bytes(*bits.first_chunk()?);
                (1 + (bits & 0x3fff), 1 + ((bits >> 14) & 0x3fff))
            }
            (b"VP8 ", [_, _, _, 0x9d, 1, 0x2a, a, b, c, d, _, ..]) => (
                (u16::from_le_bytes([*a, *b]) & 0x3fff).into(),
                (u16::from_le_bytes([*c, *d]) & 0x3fff).into(),
            ),
            (b"ANMF", _) if len > 24 => return canvas,
            (b"VP8X" | b"VP8L" | b"VP8 " | b"ANMF", _) => return None,
            _ => continue,
        };
        return canvas.is_none_or(|size| size == frame).then_some(frame);
    }
    None
}

pub(crate) fn read_images(paths: &[PathBuf], cwd: &Path) -> Result<Option<Vec<Image>>, String> {
    let mut remaining = MAX_IMAGE_BYTES;
    let mut images = Vec::with_capacity(paths.len());
    for path in paths {
        let path = cwd.join(path);
        let file = match open_image(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            other => other.map_err(|e| format!("Cannot open pasted image: {e}"))?,
        };
        let metadata = file.metadata().map_err(|e| e.to_string())?;
        if !metadata.is_file() || metadata.len() == 0 {
            return Err("Expected a nonempty regular image file".into());
        }
        if metadata.len() > remaining as u64 {
            return Err(TOO_LARGE.into());
        }
        let mut bytes = Vec::with_capacity(metadata.len() as usize);
        file.take(metadata.len())
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        remaining -= bytes.len();
        images.push(Image::from_bytes(bytes)?);
    }
    Ok(Some(images))
}

#[cfg(unix)]
fn open_image(path: &Path) -> io::Result<File> {
    use rustix::fs::{openat, statat, AtFlags, FileType, Mode, OFlags, CWD};
    use std::os::fd::AsFd;

    #[cfg(target_os = "macos")]
    let private;
    #[cfg(target_os = "macos")]
    let path = if ["/tmp", "/var", "/etc"]
        .iter()
        .any(|prefix| path.starts_with(prefix))
    {
        private = Path::new("/private").join(path.strip_prefix("/").map_err(io::Error::other)?);
        &private
    } else {
        path
    };

    let flags =
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY;
    let mut parent = None;
    let mut parts = path.components();
    let name = parts
        .next_back()
        .ok_or(io::ErrorKind::InvalidInput)?
        .as_os_str();
    for part in parts {
        let dir = parent.as_ref().map_or(CWD, AsFd::as_fd);
        parent = Some(openat(
            dir,
            part.as_os_str(),
            flags | OFlags::DIRECTORY,
            Mode::empty(),
        )?);
    }
    let dir = parent.as_ref().map_or(CWD, AsFd::as_fd);
    let stat = statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
        return Err(io::Error::other(
            "Expected a regular file, not a link or device",
        ));
    }
    Ok(openat(dir, name, flags, Mode::empty())?.into())
}

#[cfg(not(unix))]
fn open_image(path: &Path) -> io::Result<File> {
    for part in path.ancestors().filter(|part| !part.as_os_str().is_empty()) {
        if part.symlink_metadata()?.is_symlink() {
            return Err(io::Error::other("Expected an image path without links"));
        }
    }
    File::open(path)
}

fn image_extension(word: &str) -> bool {
    let bytes = word.as_bytes();
    [".png", ".jpg", ".jpeg", ".webp", ".gif"]
        .iter()
        .any(|suffix| {
            bytes[bytes.len().saturating_sub(suffix.len())..]
                .eq_ignore_ascii_case(suffix.as_bytes())
        })
}

pub(crate) fn image_paths(text: &str) -> Option<Vec<PathBuf>> {
    if text.len() > 65536 || !image_extension(text.trim_end().trim_end_matches(['\'', '"'])) {
        return None;
    }
    let mut paths = Vec::new();
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let mut word = String::new();
        let mut quote = None;
        let mut spaced = false;
        let mut chars = line.chars();
        while let Some(ch) = chars.next() {
            match (quote, ch) {
                (Some(q), c) if c == q => quote = None,
                (None, '\'' | '"') => quote = Some(ch),
                (None | Some('"'), '\\') => word.push(chars.next()?),
                (None, ' ' | '\t') if word.is_empty() => {}
                (None, ' ' | '\t') if image_extension(&word) => {
                    paths.push(local_path(std::mem::take(&mut word))?);
                    spaced = false;
                }
                (None, ' ' | '\t') if !spaced => {
                    if !word.contains('/') && chars.as_str().contains('/') {
                        return None;
                    }
                    spaced = true;
                    word.push(ch);
                }
                (None, ';' | '|' | '&' | '$' | '`' | '<' | '>' | '*' | '?' | '#') => return None,
                _ => word.push(ch),
            }
        }
        if quote.is_some() || !image_extension(&word) {
            return None;
        }
        paths.push(local_path(word)?);
    }
    Some(paths)
}

fn local_path(word: String) -> Option<PathBuf> {
    let path = if let Some(uri) = word.strip_prefix("file://") {
        let path = uri.strip_prefix("localhost").unwrap_or(uri);
        if !path.starts_with('/') || path.starts_with("//") || path.contains(['?', '#']) {
            return None;
        }
        let mut bytes = Vec::with_capacity(path.len());
        let mut chars = path.bytes();
        while let Some(byte) = chars.next() {
            bytes.push(if byte == b'%' {
                let hi = char::from(chars.next()?).to_digit(16)?;
                let lo = char::from(chars.next()?).to_digit(16)?;
                ((hi << 4) | lo) as u8
            } else {
                byte
            });
        }
        String::from_utf8(bytes).ok()?
    } else {
        word
    };
    if path.chars().any(char::is_control) || path.contains("://") || path.starts_with("//") {
        return None;
    }
    match path.strip_prefix("~/") {
        Some(rest) => Some(PathBuf::from(env::var_os("HOME")?).join(rest.trim_start_matches('/'))),
        None => Some(path.into()),
    }
}

pub fn clipboard_image() -> Result<Image, String> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        clipboard::read(clipboard::deadline()?)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    Err("Local image clipboard is not supported on this platform".into())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn copy_image(image: &Image) -> Result<(), String> {
    let deadline = clipboard::deadline()?;
    let (mime, _, _) = Image::inspect(&image.bytes)?;
    clipboard::copy(mime, &image.bytes, deadline)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn copy_image(_: &Image) -> Result<(), String> {
    Err("Local image clipboard is not supported on this platform".into())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod clipboard {
    use super::{env, io, Image, MAX_IMAGE_BYTES, TOO_LARGE};
    use rustix::event::{poll, PollFd, PollFlags, Timespec};
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    const EMPTY: &str = "No supported image on the clipboard";
    const TIMEOUT: &str = "Clipboard transfer timed out";

    pub(super) fn deadline() -> Result<Instant, String> {
        if ["SSH_CLIENT", "SSH_TTY", "SSH_CONNECTION", "TERMUX_VERSION"]
            .into_iter()
            .any(present)
        {
            return Err("Local clipboard unavailable in this session".into());
        }
        Ok(Instant::now() + Duration::from_secs(3))
    }

    fn present(name: &str) -> bool {
        env::var_os(name).is_some_and(|value| !value.is_empty())
    }

    #[cfg(target_os = "linux")]
    fn wayland() -> bool {
        present("WAYLAND_DISPLAY") || present("WAYLAND_SOCKET")
    }

    #[cfg(target_os = "linux")]
    fn x11() -> bool {
        env::var("DISPLAY").is_ok_and(|v| v.starts_with(':') || v.starts_with("unix:"))
    }

    #[cfg(target_os = "linux")]
    pub(super) fn copy(mime: &str, bytes: &[u8], deadline: Instant) -> Result<(), String> {
        if wayland() {
            let result = send("wl-copy", &["--type", mime], bytes, deadline);
            if result.is_ok() || !x11() || Instant::now() >= deadline {
                return result;
            }
        } else if !x11() {
            return Err("No local Wayland or X11 display".into());
        }
        send(
            "xclip",
            &["-selection", "clipboard", "-i", "-t", mime],
            bytes,
            deadline,
        )
    }

    #[cfg(target_os = "linux")]
    pub(super) fn read(deadline: Instant) -> Result<Image, String> {
        let display = x11();
        if wayland() {
            match run("wl-paste", &["--list-types"], 65536, deadline) {
                Ok(types) => {
                    let mime = select(&types).ok_or(EMPTY)?;
                    return Image::from_bytes(run(
                        "wl-paste",
                        &["--no-newline", "--type", mime],
                        MAX_IMAGE_BYTES,
                        deadline,
                    )?);
                }
                Err(e) if !display => return Err(e),
                Err(_) => {}
            }
        }
        if !display {
            return Err("No local Wayland or X11 display".into());
        }
        let args = |target| ["-selection", "clipboard", "-o", "-t", target];
        let targets = run("xclip", &args("TARGETS"), 65536, deadline)?;
        let mime = select(&targets).ok_or(EMPTY)?;
        Image::from_bytes(run("xclip", &args(mime), MAX_IMAGE_BYTES, deadline)?)
    }

    #[cfg(target_os = "linux")]
    fn select(types: &[u8]) -> Option<&str> {
        let types = std::str::from_utf8(types).ok()?;
        ["image/png", "image/jpeg", "image/webp", "image/gif"]
            .into_iter()
            .find_map(|mime| {
                types.lines().map(str::trim).find(|kind| {
                    kind.split_once(';')
                        .map_or(*kind, |(base, _)| base.trim())
                        .eq_ignore_ascii_case(mime)
                })
            })
    }

    #[cfg(target_os = "macos")]
    pub(super) fn copy(mime: &str, bytes: &[u8], deadline: Instant) -> Result<(), String> {
        const SCRIPT: &str = r#"ObjC.import('AppKit');
function run(argv) {
    const data = $.NSFileHandle.fileHandleWithStandardInput.readDataToEndOfFile;
    if (data.length !== Number(argv[1])) throw Error('Incomplete image');
    const board = $.NSPasteboard.generalPasteboard;
    board.declareTypesOwner($([argv[0]]), null);
    if (!board.setDataForType(data, $(argv[0]))) throw Error('Clipboard changed');
}"#;
        let kind = match mime {
            "image/png" => "public.png",
            "image/jpeg" => "public.jpeg",
            "image/webp" => "org.webmproject.webp",
            "image/gif" => "com.compuserve.gif",
            _ => return Err(EMPTY.into()),
        };
        send(
            "/usr/bin/osascript",
            &[
                "-l",
                "JavaScript",
                "-e",
                SCRIPT,
                kind,
                &bytes.len().to_string(),
            ],
            bytes,
            deadline,
        )
    }

    #[cfg(target_os = "macos")]
    pub(super) fn read(deadline: Instant) -> Result<Image, String> {
        const SCRIPT: &str = r#"ObjC.import('AppKit');
function run(argv) {
    const board = $.NSPasteboard.generalPasteboard;
    for (const type of ['public.png', 'public.jpeg', 'org.webmproject.webp', 'com.compuserve.gif', 'public.tiff']) {
        if (!board.types.containsObject($(type))) continue;
        let data = board.dataForType($(type));
        if (!data.length || data.length > Number(argv[0])) continue;
        if (type === 'public.tiff') {
            const rep = $.NSBitmapImageRep.imageRepWithData(data);
            if (rep.pixelsWide * rep.pixelsHigh > 100000000) continue;
            data = rep.representationUsingTypeProperties($.NSBitmapImageFileTypePNG, $({}));
        }
        $.NSFileHandle.fileHandleWithStandardOutput.writeData(data);
        return;
    }
}"#;
        let args = [
            "-l",
            "JavaScript",
            "-e",
            SCRIPT,
            &MAX_IMAGE_BYTES.to_string(),
        ];
        let bytes = run("/usr/bin/osascript", &args, MAX_IMAGE_BYTES, deadline)?;
        if bytes.is_empty() {
            return Err(EMPTY.into());
        }
        Image::from_bytes(bytes)
    }

    fn transfer<T>(
        command: &mut Command,
        deadline: Instant,
        exchange: impl FnOnce(&mut Child) -> io::Result<T>,
    ) -> Result<T, String> {
        let spawned = command.stderr(Stdio::null()).spawn();
        let program = command.get_program().to_string_lossy();
        let mut child = spawned.map_err(|e| format!("Cannot run {program}: {e}"))?;
        let result = exchange(&mut child).and_then(|value| {
            while Instant::now() < deadline {
                if let Some(status) = child.try_wait()? {
                    return if status.success() {
                        Ok(value)
                    } else {
                        Err(io::Error::other("Clipboard unavailable"))
                    };
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(io::Error::other(TIMEOUT))
        });
        if result.is_err() {
            let _ = child.kill();
            let _ = child.wait();
        }
        result.map_err(|e| format!("{program}: {e}"))
    }

    fn ready(fd: &mut PollFd<'_>, deadline: Instant) -> io::Result<()> {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(|| io::Error::other(TIMEOUT))?;
        let timeout = Timespec::try_from(remaining).map_err(io::Error::other)?;
        if poll(std::slice::from_mut(fd), Some(&timeout))? == 0 {
            return Err(io::Error::other(TIMEOUT));
        }
        Ok(())
    }

    fn send(
        program: &str,
        args: &[&str],
        mut bytes: &[u8],
        deadline: Instant,
    ) -> Result<(), String> {
        let mut command = Command::new(program);
        command
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null());
        transfer(&mut command, deadline, |child| {
            let stdin = child
                .stdin
                .take()
                .ok_or_else(|| io::Error::other("No clipboard input"))?;
            rustix::fs::fcntl_setfl(&stdin, rustix::fs::OFlags::NONBLOCK)?;
            let mut fd = PollFd::new(&stdin, PollFlags::OUT);
            while !bytes.is_empty() {
                ready(&mut fd, deadline)?;
                match rustix::io::write(&stdin, bytes) {
                    Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                    Ok(n) => bytes = &bytes[n..],
                    Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => continue,
                    Err(e) => return Err(e.into()),
                }
            }
            Ok(())
        })
    }

    fn run(
        program: &str,
        args: &[&str],
        limit: usize,
        deadline: Instant,
    ) -> Result<Vec<u8>, String> {
        let mut command = Command::new(program);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped());
        transfer(&mut command, deadline, |child| {
            capture(child, limit, deadline)
        })
    }

    fn capture(child: &mut Child, limit: usize, deadline: Instant) -> io::Result<Vec<u8>> {
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("No clipboard output"))?;
        let mut fd = PollFd::new(&stdout, PollFlags::IN);
        let mut bytes = Vec::with_capacity(8192);
        loop {
            ready(&mut fd, deadline)?;
            if bytes.len() == bytes.capacity() {
                bytes.reserve_exact(bytes.len().min(limit + 1 - bytes.len()));
            }
            if rustix::io::read(&stdout, rustix::buffer::spare_capacity(&mut bytes))? == 0 {
                break;
            }
            if bytes.len() > limit {
                return Err(io::Error::other(TOO_LARGE));
            }
        }
        Ok(bytes)
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn select_prefers_supported_image_and_preserves_offered_target() {
        assert_eq!(
            select(b"text/plain\nimage/webp\r\nimage/PNG;version=1\n"),
            Some("image/PNG;version=1")
        );
        assert_eq!(select(b"text/html\nimage/bmp\n"), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x04\0\0\0\xb5\x1c\x0c\x02\0\0\0\x0bIDATx\xdac\xfc\xff\x1f\0\x03\x03\x02\0\xef\xa3\xa2\x1b\0\0\0\0IEND\xaeB`\x82";
    const GIF: &[u8] = b"GIF89a\x40\x01\xf0\0\x80\0\0\0\0\0\xff\xff\xff!\xf9\x04\x01\0\0\0\0,\0\0\0\0\x01\0\x01\0\0\x02\x02D\x01\0;";
    const JPEG: &[u8] = b"\xff\xd8\xff\xe0\0\x04\xaa\xbb\xff\xff\xc2\0\x0b\x08\x02\x58\x03\x20\x01\x01\x11\0\xff\xda\0\x08\x01\x01\0\0\0\0\x7f\xff\xd9";
    const WEBP: &[u8] = b"RIFF\x12\0\0\0WEBPVP8L\x06\0\0\0\x2f\x1f\xc3\x95\0\0";

    #[test]
    fn png_and_gif_dimensions() -> Result<(), String> {
        let png = Image::from_bytes(PNG.into())?;
        assert_eq!((png.mime, png.width, png.height), ("image/png", 1, 1));
        let gif = Image::from_bytes(GIF.into())?;
        assert_eq!((gif.mime, gif.width, gif.height), ("image/gif", 320, 240));
        Ok(())
    }

    #[test]
    fn jpeg_and_webp_dimensions() -> Result<(), String> {
        let jpeg = Image::from_bytes(JPEG.into())?;
        assert_eq!(
            (jpeg.mime, jpeg.width, jpeg.height),
            ("image/jpeg", 800, 600)
        );
        let webp = Image::from_bytes(WEBP.into())?;
        assert_eq!(
            (webp.mime, webp.width, webp.height),
            ("image/webp", 800, 600)
        );
        Ok(())
    }

    #[test]
    fn rejects_truncation_and_invalid_dimensions() {
        for bytes in [PNG, GIF, JPEG, WEBP] {
            for end in 0..bytes.len() {
                assert!(Image::from_bytes(bytes[..end].into()).is_err());
            }
        }
        for width in [0u32, u32::MAX] {
            let mut image = PNG.to_vec();
            image[16..20].copy_from_slice(&width.to_be_bytes());
            assert!(Image::from_bytes(image).is_err());
        }
        let mut jpeg = JPEG.to_vec();
        jpeg[4..6].fill(0);
        assert!(Image::from_bytes(jpeg).is_err());
    }

    #[test]
    fn image_paths_preserve_order_and_decode_only_local_file_uris() {
        let text = "'/a b.png' c\\ d.JPG \"e f.webp\"\r\nfile://localhost/tmp/caf%C3%A9%201.gif\n/tmp/a b.jpeg\nfile:///tmp/%2520.png";
        let expected = [
            "/a b.png",
            "c d.JPG",
            "e f.webp",
            "/tmp/café 1.gif",
            "/tmp/a b.jpeg",
            "/tmp/%20.png",
        ];
        assert_eq!(
            image_paths(text),
            Some(expected.into_iter().map(PathBuf::from).collect())
        );
    }

    #[test]
    fn rejects_mixed_prompts_commands_and_remote_locations_as_a_whole() {
        for text in [
            "describe /tmp/a.png",
            "a.png\nexplain this",
            "foo.txt\nbar.jpg",
            "$(cat file).png",
            "file://example.org/a.png",
            "https://example.org/a.png",
            "file:///bad%00.png",
            "'unfinished.png",
        ] {
            assert_eq!(image_paths(text), None, "{text}");
        }
    }
}
