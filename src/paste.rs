use std::collections::VecDeque;
use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use base64::{engine::general_purpose::STANDARD, Engine as _};

use crate::media::MAX_IMAGE_BYTES;

const MAX_PASTES: usize = 4;
const INACTIVITY: Duration = Duration::from_secs(15);
const MAX_LISTING_BYTES: usize = 64 * 1024;
const READ_CHUNK_BYTES: usize = 4096;
const MAX_PASSWORD_BYTES: usize = 512;
const MIME_PRIORITY: &[&str] = &[
    "image/png",
    "image/jpeg",
    "image/webp",
    "image/gif",
    "text/uri-list",
    "text/plain",
    "text/html",
];

pub fn enable() -> &'static str {
    "\x1b[?5522h"
}

pub fn disable() -> &'static str {
    "\x1b[?5522l"
}

pub fn should_collapse_text(text: &str) -> bool {
    text.chars().nth(1000).is_some() || text.split('\n').nth(10).is_some()
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum PasteError {
    Malformed,
    Base64,
    Refused,
    Unsupported,
    Empty,
    TooLarge,
    Busy,
    Timeout,
}

impl fmt::Display for PasteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Malformed => "invalid clipboard packet or sequence",
            Self::Base64 => "invalid clipboard encoding",
            Self::Refused => "clipboard read refused",
            Self::Unsupported => "no supported clipboard type",
            Self::Empty => "clipboard paste was empty",
            Self::TooLarge => "clipboard paste exceeds the size limit",
            Self::Busy => "too many pastes in progress",
            Self::Timeout => "Clipboard transfer timed out. Paste again.",
        })
    }
}

impl std::error::Error for PasteError {}

#[derive(Debug, PartialEq, Eq)]
pub enum Transition {
    Ignored,
    Read(String),
    Done { mime: String, bytes: Vec<u8> },
    Failed(PasteError),
}

#[derive(Default)]
pub struct PasteController {
    pending: VecDeque<Transfer>,
}

impl PasteController {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_reading(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn timeout(&self) -> Option<Duration> {
        self.pending
            .iter()
            .filter_map(Transfer::deadline)
            .min()
            .map(|deadline| deadline.saturating_duration_since(Instant::now()))
    }

    pub fn expire(&mut self) {
        if !self.pending.is_empty() {
            self.expire_at(Instant::now());
        }
    }

    fn expire_at(&mut self, now: Instant) {
        for transfer in &mut self.pending {
            if transfer.expired(now) {
                *transfer = Transfer::Failed(PasteError::Timeout);
            }
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Transition {
        self.feed_at(bytes, Instant::now())
    }

    fn feed_at(&mut self, bytes: &[u8], now: Instant) -> Transition {
        let packet = match Packet::parse(bytes) {
            Ok(None) => return Transition::Ignored,
            Ok(Some(packet)) => packet,
            Err(error) => return Transition::Failed(error),
        };
        if let Some(transfer) = self.pending.iter_mut().find(|t| t.matches(&packet)) {
            match transfer.advance(&packet, now) {
                Ok(Some(request)) => return Transition::Read(request),
                Ok(None) => {}
                Err(error) => *transfer = Transfer::Failed(error),
            }
            return self.next_ready().unwrap_or(Transition::Ignored);
        }
        match (packet.password, packet.id, packet.status) {
            (Some(password), None, Some("OK")) => {
                if self.pending.len() == MAX_PASTES {
                    return Transition::Failed(PasteError::Busy);
                }
                match Transfer::offer(password, &packet, now) {
                    Ok(offer) => self.pending.push_back(offer),
                    Err(error) => return Transition::Failed(error),
                }
                Transition::Ignored
            }
            (None, Some(_), _) | (Some(_), None, Some("DATA" | "DONE")) => Transition::Ignored,
            _ if matches!(packet.frame(), Err(PasteError::Refused)) => {
                Transition::Failed(PasteError::Refused)
            }
            _ => Transition::Failed(PasteError::Malformed),
        }
    }

    pub fn next_ready(&mut self) -> Option<Transition> {
        let result = match self.pending.front_mut()? {
            Transfer::Done { mime, bytes } => Transition::Done {
                mime: (*mime).to_owned(),
                bytes: std::mem::take(bytes),
            },
            Transfer::Failed(error) => Transition::Failed(*error),
            Transfer::Offer { .. } | Transfer::Read { .. } => return None,
        };
        self.pending.pop_front();
        Some(result)
    }
}

enum Transfer {
    Offer {
        password: String,
        primary: bool,
        listing: Vec<u8>,
        deadline: Instant,
    },
    Read {
        id: String,
        mime: &'static str,
        encoded: String,
        bytes: Option<Vec<u8>>,
        deadline: Instant,
    },
    Done {
        mime: &'static str,
        bytes: Vec<u8>,
    },
    Failed(PasteError),
}

impl Transfer {
    fn deadline(&self) -> Option<Instant> {
        match self {
            Self::Offer { deadline, .. } | Self::Read { deadline, .. } => Some(*deadline),
            Self::Done { .. } | Self::Failed(_) => None,
        }
    }

    fn expired(&self, now: Instant) -> bool {
        self.deadline().is_some_and(|deadline| deadline <= now)
    }

    fn offer(password: &str, packet: &Packet<'_>, now: Instant) -> Result<Self, PasteError> {
        let Frame::Ok { primary } = packet.frame()? else {
            return Err(PasteError::Malformed);
        };
        if password.is_empty()
            || STANDARD
                .decode_slice(password, &mut [0; MAX_PASSWORD_BYTES])
                .is_err()
        {
            return Err(PasteError::Base64);
        }
        Ok(Self::Offer {
            password: password.to_owned(),
            primary,
            listing: Vec::new(),
            deadline: now + INACTIVITY,
        })
    }

    fn matches(&self, packet: &Packet<'_>) -> bool {
        match self {
            Self::Offer { password, .. } => packet.password == Some(password.as_str()),
            Self::Read { id, .. } => packet.id == Some(id.as_str()),
            Self::Done { .. } | Self::Failed(_) => false,
        }
    }

    fn advance(&mut self, packet: &Packet<'_>, now: Instant) -> Result<Option<String>, PasteError> {
        if self.expired(now) {
            return Err(PasteError::Timeout);
        }
        match (&mut *self, packet.frame()?) {
            (
                Self::Offer {
                    listing, deadline, ..
                },
                Frame::Data("Lg==", data),
            ) => {
                append(listing, data, MAX_LISTING_BYTES)?;
                if !data.is_empty() {
                    *deadline = now + INACTIVITY;
                }
            }
            (
                Self::Offer {
                    password,
                    primary,
                    listing,
                    ..
                },
                Frame::Done,
            ) => {
                static NEXT_ID: AtomicUsize = AtomicUsize::new(1);
                let types = std::str::from_utf8(listing).map_err(|_| PasteError::Malformed)?;
                let mime = MIME_PRIORITY
                    .iter()
                    .copied()
                    .find(|&mime| types.split_ascii_whitespace().any(|t| t == mime))
                    .ok_or(PasteError::Unsupported)?;
                let id = format!("eukhe-{}", NEXT_ID.fetch_add(1, Ordering::Relaxed));
                let location = if *primary { ":loc=primary" } else { "" };
                let encoded = STANDARD.encode(mime);
                let request = format!(
                    "\x1b]5522;type=read:id={id}{location}:pw={password}:name=UGFzdGUgZXZlbnQ=;{encoded}\x1b\\"
                );
                *self = Self::Read {
                    id,
                    mime,
                    encoded,
                    bytes: None,
                    deadline: now + INACTIVITY,
                };
                return Ok(Some(request));
            }
            (
                Self::Read {
                    bytes: slot @ None,
                    deadline,
                    ..
                },
                Frame::Ok { .. },
            ) => {
                *slot = Some(Vec::new());
                *deadline = now + INACTIVITY;
            }
            (
                Self::Read {
                    encoded,
                    bytes: Some(bytes),
                    deadline,
                    ..
                },
                Frame::Data(mime, data),
            ) if mime == encoded.as_str() => {
                let limit = MAX_IMAGE_BYTES.min(bytes.len() + READ_CHUNK_BYTES);
                append(bytes, data, limit)?;
                if !data.is_empty() {
                    *deadline = now + INACTIVITY;
                }
            }
            (
                Self::Read {
                    mime,
                    bytes: Some(bytes),
                    ..
                },
                Frame::Done,
            ) => {
                if bytes.is_empty() {
                    return Err(PasteError::Empty);
                }
                *self = Self::Done {
                    mime,
                    bytes: std::mem::take(bytes),
                };
            }
            _ => return Err(PasteError::Malformed),
        }
        Ok(None)
    }
}

#[derive(Default)]
struct Packet<'a> {
    status: Option<&'a str>,
    id: Option<&'a str>,
    password: Option<&'a str>,
    location: Option<&'a str>,
    mime: Option<&'a str>,
    data: &'a [u8],
}

enum Frame<'a> {
    Ok { primary: bool },
    Data(&'a str, &'a [u8]),
    Done,
}

impl<'a> Packet<'a> {
    fn parse(bytes: &'a [u8]) -> Result<Option<Self>, PasteError> {
        let mut parts = bytes.splitn(2, |&b| b == b';');
        let header = parts.next().ok_or(PasteError::Malformed)?;
        let header = std::str::from_utf8(header).map_err(|_| PasteError::Malformed)?;
        let mut packet = Self {
            data: parts.next().unwrap_or_default(),
            ..Self::default()
        };
        let mut kind = None;
        for field in header.split(':') {
            let (key, value) = field.split_once('=').ok_or(PasteError::Malformed)?;
            let slot = match key {
                "type" => &mut kind,
                "status" => &mut packet.status,
                "id" => &mut packet.id,
                "pw" => &mut packet.password,
                "loc" => &mut packet.location,
                "mime" => &mut packet.mime,
                _ => continue,
            };
            if slot.replace(value).is_some() {
                return Err(PasteError::Malformed);
            }
        }
        match kind {
            Some("read") => Ok(Some(packet)),
            Some(_) => Ok(None),
            None => Err(PasteError::Malformed),
        }
    }

    fn frame(&self) -> Result<Frame<'a>, PasteError> {
        if self.id.is_some() && self.password.is_some() {
            return Err(PasteError::Malformed);
        }
        match (self.status, self.location, self.mime, self.data) {
            (Some("OK"), None, None, []) => Ok(Frame::Ok { primary: false }),
            (Some("OK"), Some("primary"), None, []) => Ok(Frame::Ok { primary: true }),
            (Some("DATA"), None, Some(mime), data) => Ok(Frame::Data(mime, data)),
            (Some("DONE"), None, None, []) => Ok(Frame::Done),
            (Some("EPERM" | "EBUSY" | "EIO" | "EINVAL" | "ENOSYS"), ..) => Err(PasteError::Refused),
            _ => Err(PasteError::Malformed),
        }
    }
}

fn append(bytes: &mut Vec<u8>, data: &[u8], limit: usize) -> Result<(), PasteError> {
    if data.len() > (limit - bytes.len()).div_ceil(3) * 4 {
        return Err(PasteError::TooLarge);
    }
    STANDARD
        .decode_vec(data, bytes)
        .map_err(|_| PasteError::Base64)?;
    if bytes.len() > limit {
        return Err(PasteError::TooLarge);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn start_read(c: &mut PasteController, pw: &str, now: Instant) -> Result<String, &'static str> {
        for frame in ["OK", "DATA:mime=Lg==;dGV4dC9wbGFpbg==", "DONE"] {
            let packet = format!("type=read:pw={pw}:status={frame}");
            if let Transition::Read(request) = c.feed_at(packet.as_bytes(), now) {
                let (_, tail) = request.split_once(":id=").ok_or("missing read ID")?;
                let (id, _) = tail.split_once(':').ok_or("missing ID delimiter")?;
                return Ok(id.to_owned());
            }
        }
        Err("no read request")
    }

    #[test]
    fn stalled_read_releases_completed_paste_without_expiring_live_offer(
    ) -> Result<(), &'static str> {
        let mut c = PasteController::new();
        let start = Instant::now();
        let first = start_read(&mut c, "YQ==", start)?;
        let second = start_read(&mut c, "Yg==", start)?;
        for frame in ["OK", "DATA:mime=dGV4dC9wbGFpbg==;Yg==", "DONE"] {
            let packet = format!("type=read:id={second}:status={frame}");
            assert_eq!(c.feed_at(packet.as_bytes(), start), Transition::Ignored);
        }
        c.feed_at(b"type=read:status=OK:pw=Yw==", start);
        let later = start + Duration::from_secs(10);
        c.feed_at(
            b"type=read:status=DATA:pw=Yw==:mime=Lg==;dGV4dC9wbGFpbg==",
            later,
        );
        c.feed_at(b"type=read:status=OK:id=foreign", later);
        c.expire_at(start + Duration::from_secs(14));
        assert_eq!(c.next_ready(), None);
        let expiry = start + Duration::from_secs(15);
        c.expire_at(expiry);
        assert_eq!(
            c.next_ready(),
            Some(Transition::Failed(PasteError::Timeout))
        );
        assert_eq!(
            c.next_ready(),
            Some(Transition::Done {
                mime: "text/plain".into(),
                bytes: b"b".to_vec()
            })
        );
        assert_eq!(c.next_ready(), None);
        let late = format!("type=read:id={first}:status=EPERM");
        assert_eq!(c.feed_at(late.as_bytes(), expiry), Transition::Ignored);
        assert!(matches!(
            c.feed_at(b"type=read:status=DONE:pw=Yw==", expiry),
            Transition::Read(_)
        ));
        Ok(())
    }

    #[test]
    fn stale_offer_behind_active_read_expires_in_place() -> Result<(), &'static str> {
        let mut c = PasteController::new();
        let start = Instant::now();
        let first = start_read(&mut c, "YQ==", start)?;
        c.feed_at(b"type=read:status=OK:pw=Yg==", start);
        let later = start + Duration::from_secs(10);
        let ok = format!("type=read:id={first}:status=OK");
        c.feed_at(ok.as_bytes(), later);
        c.feed_at(b"type=read:status=DATA:pw=Yg==:mime=Lg==;", later);
        let expiry = start + Duration::from_secs(15);
        c.expire_at(expiry);
        assert_eq!(c.next_ready(), None);
        let done = format!("type=read:id={first}:status=DONE");
        assert_eq!(
            c.feed_at(done.as_bytes(), expiry),
            Transition::Failed(PasteError::Empty)
        );
        assert_eq!(c.timeout(), None);
        assert_eq!(
            c.next_ready(),
            Some(Transition::Failed(PasteError::Timeout))
        );
        assert!(!c.is_reading());
        Ok(())
    }
}
