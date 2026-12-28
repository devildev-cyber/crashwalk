//! The parts of the PostgreSQL frontend/backend protocol that are needed to find steps.
//!
//! Messages are cut out of the byte stream whole and forwarded unchanged. Only their meaning is read.

use std::fmt::Write as _;

use bytes::{Bytes, BytesMut};

/// PostgreSQL itself refuses messages of 1 GB and more.
const MAX_MESSAGE: usize = 0x3fff_ffff;
/// The first message of a connection is small. PostgreSQL's own limit is 10,000 bytes.
const MAX_STARTUP: usize = 10_000;

const SSL_REQUEST: u32 = 80_877_103;
const GSS_ENCRYPTION_REQUEST: u32 = 80_877_104;
const CANCEL_REQUEST: u32 = 80_877_102;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum WireError {
    #[error("a message claims a length of {0} bytes, which PostgreSQL does not allow")]
    BadLength(u32),
    #[error("the {0} message ends too early")]
    Truncated(&'static str),
    #[error("unknown message type '{0}' (0x{1:02x}) from the service")]
    UnknownFrontend(char, u8),
    #[error("the service started a TLS handshake without asking first (sslnegotiation=direct); use sslmode=disable or prefer")]
    DirectTls,
    #[error("the service speaks protocol version {0}.{1}; only version 3 is supported")]
    ProtocolVersion(u32, u32),
}

/// One whole message. The first message of a connection has no type byte.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub tag: Option<u8>,
    pub bytes: Bytes,
}

impl Frame {
    #[must_use]
    pub fn body(&self) -> &[u8] {
        let head = if self.tag.is_some() { 5 } else { 4 };
        self.bytes.get(head..).unwrap_or_default()
    }
}

/// Cuts a byte stream into messages, however the bytes arrive.
#[derive(Debug)]
pub struct Framer {
    buffer: BytesMut,
    startup: bool,
}

impl Framer {
    /// For bytes sent by a client, whose first messages have no type byte.
    #[must_use]
    pub fn for_client() -> Framer {
        Framer { buffer: BytesMut::new(), startup: true }
    }

    /// For bytes sent by a server.
    #[must_use]
    pub fn for_server() -> Framer {
        Framer { buffer: BytesMut::new(), startup: false }
    }

    pub fn push(&mut self, bytes: &[u8]) {
        self.buffer.extend_from_slice(bytes);
    }

    /// Call this after the startup message. Requests for encryption can come before it.
    pub fn startup_done(&mut self) {
        self.startup = false;
    }

    /// The next whole message, or `None` until more bytes arrive.
    pub fn next_frame(&mut self) -> Result<Option<Frame>, WireError> {
        let head = usize::from(!self.startup);
        if self.startup && self.buffer.first() == Some(&0x16) {
            return Err(WireError::DirectTls);
        }
        let Some(&[a, b, c, d]) = self.buffer.get(head..head + 4) else {
            return Ok(None);
        };
        let claimed = u32::from_be_bytes([a, b, c, d]);
        let length = claimed as usize;
        let max = if self.startup { MAX_STARTUP } else { MAX_MESSAGE };
        if length < 4 || length > max {
            return Err(WireError::BadLength(claimed));
        }
        if self.buffer.len() < head + length {
            return Ok(None);
        }
        let bytes = self.buffer.split_to(head + length).freeze();
        let tag = if self.startup { None } else { bytes.first().copied() };
        Ok(Some(Frame { tag, bytes }))
    }
}

/// Reads the fields of one message.
struct Fields<'a> {
    rest: &'a [u8],
    message: &'static str,
}

impl<'a> Fields<'a> {
    fn new(message: &'static str, rest: &'a [u8]) -> Self {
        Fields { rest, message }
    }

    fn take(&mut self, count: usize) -> Result<&'a [u8], WireError> {
        if self.rest.len() < count {
            return Err(WireError::Truncated(self.message));
        }
        let (taken, rest) = self.rest.split_at(count);
        self.rest = rest;
        Ok(taken)
    }

    fn text(&mut self) -> Result<String, WireError> {
        let end = self.rest.iter().position(|b| *b == 0).ok_or(WireError::Truncated(self.message))?;
        let text = String::from_utf8_lossy(&self.rest[..end]).into_owned();
        self.rest = &self.rest[end + 1..];
        Ok(text)
    }

    fn byte(&mut self) -> Result<u8, WireError> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, WireError> {
        let b = self.take(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    fn u32(&mut self) -> Result<u32, WireError> {
        let b = self.take(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }
}

/// A message without a type byte.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Startup {
    Tls,
    GssEncryption,
    Cancel,
    Session { parameters: Vec<(String, String)> },
}

impl Startup {
    pub fn parse(frame: &Frame) -> Result<Startup, WireError> {
        let mut fields = Fields::new("startup", frame.body());
        match fields.u32()? {
            SSL_REQUEST => Ok(Startup::Tls),
            GSS_ENCRYPTION_REQUEST => Ok(Startup::GssEncryption),
            CANCEL_REQUEST => Ok(Startup::Cancel),
            version if version >> 16 == 3 => {
                let mut parameters = Vec::new();
                loop {
                    let name = fields.text()?;
                    if name.is_empty() {
                        return Ok(Startup::Session { parameters });
                    }
                    parameters.push((name, fields.text()?));
                }
            }
            version => Err(WireError::ProtocolVersion(version >> 16, version & 0xffff)),
        }
    }
}

/// What a `Close` message refers to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Statement,
    Portal,
}

/// A message from the service.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Frontend {
    Query(String),
    Parse { statement: String, sql: String },
    Bind { portal: String, statement: String, values: Vec<Option<String>> },
    Execute { portal: String },
    Close { target: Target, name: String },
    Describe,
    Sync,
    Flush,
    FunctionCall { oid: u32 },
    CopyData,
    CopyDone,
    CopyFail,
    Password,
    Terminate,
}

impl Frontend {
    pub fn parse(frame: &Frame) -> Result<Frontend, WireError> {
        let tag = frame.tag.unwrap_or_default();
        let body = frame.body();
        Ok(match tag {
            b'Q' => Frontend::Query(Fields::new("Query", body).text()?),
            b'P' => {
                let mut fields = Fields::new("Parse", body);
                Frontend::Parse { statement: fields.text()?, sql: fields.text()? }
            }
            b'B' => parse_bind(body)?,
            b'E' => Frontend::Execute { portal: Fields::new("Execute", body).text()? },
            b'C' => {
                let mut fields = Fields::new("Close", body);
                let target = if fields.byte()? == b'S' { Target::Statement } else { Target::Portal };
                Frontend::Close { target, name: fields.text()? }
            }
            b'D' => Frontend::Describe,
            b'S' => Frontend::Sync,
            b'H' => Frontend::Flush,
            b'F' => Frontend::FunctionCall { oid: Fields::new("FunctionCall", body).u32()? },
            b'd' => Frontend::CopyData,
            b'c' => Frontend::CopyDone,
            b'f' => Frontend::CopyFail,
            b'p' => Frontend::Password,
            b'X' => Frontend::Terminate,
            other => return Err(WireError::UnknownFrontend(char::from(other), other)),
        })
    }
}

fn parse_bind(body: &[u8]) -> Result<Frontend, WireError> {
    let mut fields = Fields::new("Bind", body);
    let portal = fields.text()?;
    let statement = fields.text()?;
    let formats = (0..fields.u16()?).map(|_| fields.u16()).collect::<Result<Vec<_>, _>>()?;
    let count = usize::from(fields.u16()?);
    let mut values = Vec::with_capacity(count);
    for index in 0..count {
        let length = fields.u32()?;
        if length == u32::MAX {
            values.push(None);
            continue;
        }
        let bytes = fields.take(length as usize)?;
        // No format codes means text for all, and a single one applies to all.
        let format = if formats.len() == 1 { formats[0] } else { formats.get(index).copied().unwrap_or(0) };
        values.push(Some(show_value(bytes, format == 1)));
    }
    Ok(Frontend::Bind { portal, statement, values })
}

/// Values are only shown to a person, so a binary value is shown as its bytes.
fn show_value(bytes: &[u8], binary: bool) -> String {
    const LONGEST: usize = 200;
    if !binary {
        return shorten(&String::from_utf8_lossy(bytes), LONGEST);
    }
    let mut shown = String::from("\\x");
    for byte in bytes.iter().take(LONGEST / 2) {
        // Writing to a String cannot fail.
        let _ = write!(shown, "{byte:02x}");
    }
    if bytes.len() > LONGEST / 2 {
        shown.push('…');
    }
    shown
}

/// Cut a text that is only shown to a person.
#[must_use]
pub fn shorten(text: &str, longest: usize) -> String {
    match text.char_indices().nth(longest) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

/// The state of the transaction after a request, as PostgreSQL reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transaction {
    Idle,
    Open,
    Failed,
}

/// A message from PostgreSQL. Everything that does not matter for finding steps is `Other`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Backend {
    ReadyForQuery(Transaction),
    CommandComplete(String),
    Error {
        code: String,
        message: String,
    },
    CopyIn,
    /// Notices, notifications and parameter changes can arrive at any time.
    Unsolicited,
    Other,
}

impl Backend {
    pub fn parse(frame: &Frame) -> Result<Backend, WireError> {
        let body = frame.body();
        Ok(match frame.tag.unwrap_or_default() {
            b'Z' => Backend::ReadyForQuery(match body.first() {
                Some(b'T') => Transaction::Open,
                Some(b'E') => Transaction::Failed,
                Some(_) => Transaction::Idle,
                None => return Err(WireError::Truncated("ReadyForQuery")),
            }),
            b'C' => Backend::CommandComplete(Fields::new("CommandComplete", body).text()?),
            b'E' => {
                let mut fields = Fields::new("ErrorResponse", body);
                let (mut code, mut message) = (String::new(), String::new());
                loop {
                    match fields.byte()? {
                        0 => return Ok(Backend::Error { code, message }),
                        b'C' => code = fields.text()?,
                        b'M' => message = fields.text()?,
                        _ => {
                            fields.text()?;
                        }
                    }
                }
            }
            b'G' => Backend::CopyIn,
            b'A' | b'N' | b'S' => Backend::Unsolicited,
            _ => Backend::Other,
        })
    }
}

/// An error in the form PostgreSQL uses, so that every driver can show it.
#[must_use]
pub fn fatal_error(message: &str) -> Bytes {
    let mut body = Vec::new();
    for (field, text) in [(b'S', "FATAL"), (b'V', "FATAL"), (b'C', "0A000"), (b'M', message)] {
        body.push(field);
        body.extend_from_slice(text.as_bytes());
        body.push(0);
    }
    body.push(0);
    let length = u32::try_from(body.len() + 4).unwrap_or(u32::MAX);
    let mut frame = vec![b'E'];
    frame.extend_from_slice(&length.to_be_bytes());
    frame.extend_from_slice(&body);
    Bytes::from(frame)
}

#[cfg(test)]
pub(crate) mod testing {
    /// Build a message with a type byte.
    pub fn message(tag: u8, body: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        out.extend_from_slice(&(body.len() as u32 + 4).to_be_bytes());
        out.extend_from_slice(body);
        out
    }

    /// Build a message without one.
    pub fn startup(code: u32, rest: &[u8]) -> Vec<u8> {
        let mut out = (rest.len() as u32 + 8).to_be_bytes().to_vec();
        out.extend_from_slice(&code.to_be_bytes());
        out.extend_from_slice(rest);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{message, startup};
    use super::*;

    /// A client conversation that contains every kind of message.
    fn client_stream() -> Vec<Vec<u8>> {
        let mut bind = b"portal\0stmt\0".to_vec();
        for number in [2u16, 0, 1, 3] {
            bind.extend_from_slice(&number.to_be_bytes());
        }
        bind.extend_from_slice(&2u32.to_be_bytes());
        bind.extend_from_slice(b"42");
        bind.extend_from_slice(&4u32.to_be_bytes());
        bind.extend_from_slice(&7u32.to_be_bytes());
        bind.extend_from_slice(&u32::MAX.to_be_bytes());
        bind.extend_from_slice(&0u16.to_be_bytes());
        vec![
            startup(SSL_REQUEST, b""),
            startup(GSS_ENCRYPTION_REQUEST, b""),
            startup(3 << 16, b"user\0postgres\0database\0shop\0\0"),
            message(b'p', b"secret\0"),
            message(b'Q', "SELECT 'é'\0".as_bytes()),
            message(b'P', b"stmt\0SELECT $1\0\0\0"),
            message(b'B', &bind),
            message(b'D', b"Pportal\0"),
            message(b'E', b"portal\0\0\0\0\0"),
            message(b'C', b"Sstmt\0"),
            message(b'H', b""),
            message(b'S', b""),
            message(b'd', b"1\t2\n"),
            message(b'c', b""),
            message(b'f', b"stop\0"),
            message(b'F', &[0, 0, 5, 57, 0, 0]),
            message(b'X', b""),
        ]
    }

    fn server_stream() -> Vec<Vec<u8>> {
        vec![
            message(b'R', &[0, 0, 0, 0]),
            message(b'S', b"server_version\x0016.2\0"),
            message(b'K', &[0, 0, 0, 1, 0, 0, 0, 2]),
            message(b'Z', b"I"),
            message(b'T', &[0, 0]),
            message(b'D', &[0, 1, 0, 0, 0, 1, b'x']),
            message(b'C', b"SELECT 1\0"),
            message(b'N', b"SNOTICE\0\0"),
            message(b'Z', b"T"),
            message(b'E', b"SERROR\0C23505\0Mduplicate key\0\0"),
            message(b'Z', b"E"),
            message(b'G', &[0, 0, 0]),
        ]
    }

    /// Feed `chunks` and return the messages, with the client's startup phase handled as the proxy does.
    fn frames(mut framer: Framer, chunks: &[&[u8]]) -> Vec<Frame> {
        let mut out = Vec::new();
        for chunk in chunks {
            framer.push(chunk);
            while let Some(frame) = framer.next_frame().unwrap() {
                if frame.tag.is_none() && matches!(Startup::parse(&frame), Ok(Startup::Session { .. })) {
                    framer.startup_done();
                }
                out.push(frame);
            }
        }
        out
    }

    fn check_every_split(messages: &[Vec<u8>], framer: fn() -> Framer) {
        let stream = messages.concat();
        let whole = frames(framer(), &[&stream]);
        let bytes: Vec<Vec<u8>> = whole.iter().map(|f| f.bytes.to_vec()).collect();
        assert_eq!(bytes, messages, "messages come out whole and unchanged");
        for first in 0..=stream.len() {
            let (a, b) = stream.split_at(first);
            assert_eq!(frames(framer(), &[a, b]), whole, "split at byte {first}");
            // A second cut, close enough to fall into the same message.
            for second in 0..=b.len().min(12) {
                let pieces = [a, &b[..second], &b[second..]];
                assert_eq!(frames(framer(), &pieces), whole, "cut at {first} and +{second}");
            }
        }
        let single: Vec<&[u8]> = stream.chunks(1).collect();
        assert_eq!(frames(framer(), &single), whole, "one byte at a time");
    }

    #[test]
    fn client_messages_split_at_every_byte() {
        check_every_split(&client_stream(), Framer::for_client);
    }

    #[test]
    fn server_messages_split_at_every_byte() {
        check_every_split(&server_stream(), Framer::for_server);
    }

    #[test]
    fn client_messages_are_understood() {
        let all = frames(Framer::for_client(), &[&client_stream().concat()]);
        assert_eq!(Startup::parse(&all[0]), Ok(Startup::Tls));
        assert_eq!(Startup::parse(&all[1]), Ok(Startup::GssEncryption));
        let parsed: Vec<Frontend> = all[3..].iter().map(|f| Frontend::parse(f).unwrap()).collect();
        let expected = [
            Frontend::Password,
            Frontend::Query("SELECT 'é'".into()),
            Frontend::Parse { statement: "stmt".into(), sql: "SELECT $1".into() },
            Frontend::Bind {
                portal: "portal".into(),
                statement: "stmt".into(),
                values: vec![Some("42".into()), Some("\\x00000007".into()), None],
            },
            Frontend::Describe,
            Frontend::Execute { portal: "portal".into() },
            Frontend::Close { target: Target::Statement, name: "stmt".into() },
            Frontend::Flush,
            Frontend::Sync,
            Frontend::CopyData,
            Frontend::CopyDone,
            Frontend::CopyFail,
            Frontend::FunctionCall { oid: 1337 },
            Frontend::Terminate,
        ];
        assert_eq!(parsed, expected);
    }

    #[test]
    fn server_messages_are_understood() {
        let all = frames(Framer::for_server(), &[&server_stream().concat()]);
        let parsed: Vec<Backend> = all.iter().map(|f| Backend::parse(f).unwrap()).collect();
        assert_eq!(parsed[3], Backend::ReadyForQuery(Transaction::Idle));
        assert_eq!(parsed[6], Backend::CommandComplete("SELECT 1".into()));
        assert_eq!(parsed[7], Backend::Unsolicited);
        assert_eq!(parsed[8], Backend::ReadyForQuery(Transaction::Open));
        assert_eq!(parsed[9], Backend::Error { code: "23505".into(), message: "duplicate key".into() });
        assert_eq!(parsed[10], Backend::ReadyForQuery(Transaction::Failed));
        assert_eq!(parsed[11], Backend::CopyIn);
    }

    #[test]
    fn a_message_cut_short_inside_is_an_error_and_never_a_panic() {
        for whole in client_stream().iter().skip(3).chain(&server_stream()) {
            for keep in 0..whole.len() - 5 {
                let mut framer = Framer::for_server();
                framer.push(&message(whole[0], &whole[5..5 + keep]));
                let frame = framer.next_frame().unwrap().unwrap();
                let _ = Frontend::parse(&frame);
                let _ = Backend::parse(&frame);
            }
        }
        let mut framer = Framer::for_server();
        framer.push(&message(b'B', b"p\0s\0\0\x01"));
        let frame = framer.next_frame().unwrap().unwrap();
        assert_eq!(Frontend::parse(&frame), Err(WireError::Truncated("Bind")));
    }

    #[test]
    fn nonsense_is_named() {
        let first_error = |mut framer: Framer, bytes: &[u8]| {
            framer.push(bytes);
            framer.next_frame().unwrap_err()
        };
        assert_eq!(first_error(Framer::for_server(), &[b'Q', 0, 0, 0, 3]), WireError::BadLength(3));
        assert_eq!(first_error(Framer::for_client(), &[0x16, 3, 1, 0, 200]), WireError::DirectTls);
        let http = first_error(Framer::for_client(), b"GET / HTTP/1.1\r\n\r\n");
        assert!(matches!(http, WireError::BadLength(_)));
        let old = Frame { tag: None, bytes: startup(2 << 16, b"\0").into() };
        assert_eq!(Startup::parse(&old), Err(WireError::ProtocolVersion(2, 0)));
        let odd = Frame { tag: Some(b'?'), bytes: message(b'?', b"").into() };
        assert_eq!(Frontend::parse(&odd), Err(WireError::UnknownFrontend('?', b'?')));
    }

    #[test]
    fn our_own_error_is_readable() {
        let frame = Frame { tag: Some(b'E'), bytes: fatal_error("no replication") };
        let expected = Backend::Error { code: "0A000".into(), message: "no replication".into() };
        assert_eq!(Backend::parse(&frame), Ok(expected));
    }
}
