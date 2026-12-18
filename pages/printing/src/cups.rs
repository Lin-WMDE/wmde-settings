// SPDX-License-Identifier: GPL-3.0-only

//! The operations the printers page runs against the local cupsd, as the user.
//!
//! Requests go as HTTP/1.1 POSTs over cupsd's domain socket. An operation that wants a known
//! user answers 401 with `PeerCred`; the request is then sent again with that scheme, and
//! cupsd checks the name against the socket's peer credentials.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use crate::ipp::{self, Attribute, Group, Message, Value, tag};

/// cupsd's local socket; it exists only while CUPS is installed and its socket unit enabled.
pub const SOCKET: &str = "/run/cups/cups.sock";

/// The page CUPS prints for a test. cupsd types it itself: a queue that takes the banner only
/// through its filters refuses the type named outright.
pub const TEST_PAGE: &str = "/usr/share/cups/data/testprint";

/// Getting the PPD list from every driver can take a while.
const TIMEOUT: Duration = Duration::from_secs(60);

/// Operation codes.
pub mod op {
    pub const PRINT_JOB: u16 = 0x0002;
    pub const CANCEL_JOB: u16 = 0x0008;
    pub const GET_JOBS: u16 = 0x000a;
    pub const GET_PRINTER_ATTRIBUTES: u16 = 0x000b;
    pub const CREATE_PRINTER_SUBSCRIPTIONS: u16 = 0x0016;
    pub const RENEW_SUBSCRIPTION: u16 = 0x0018;
    pub const CANCEL_SUBSCRIPTION: u16 = 0x001b;
    pub const CUPS_GET_DEFAULT: u16 = 0x4001;
    pub const CUPS_GET_PRINTERS: u16 = 0x4002;
    pub const CUPS_GET_PPDS: u16 = 0x400c;
}

/// `printer-type` bit of a class.
const PRINTER_TYPE_CLASS: i32 = 0x0001;

/// The events the page refreshes on.
const EVENTS: &[&str] = &[
    "printer-added",
    "printer-deleted",
    "printer-modified",
    "printer-state-changed",
    "printer-config-changed",
    "job-created",
    "job-completed",
    "job-state-changed",
    "job-stopped",
    "server-restarted",
];

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    /// An HTTP status other than 200.
    Http(u16),
    /// An IPP status of an error, with cupsd's message.
    Ipp(u16, String),
    Decode(ipp::DecodeError),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(why) => write!(f, "cupsd: {why}"),
            Self::Http(status) => write!(f, "cupsd answered HTTP {status}"),
            Self::Ipp(status, message) => write!(f, "cupsd: IPP status {status:#06x}: {message}"),
            Self::Decode(why) => write!(f, "cupsd: {why}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(why: std::io::Error) -> Self {
        Self::Io(why)
    }
}

/// CUPS is installed: cupsd answers on its socket.
pub fn installed() -> bool {
    Path::new(SOCKET).exists()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Printer {
    pub name: String,
    /// The description the user sees; may be empty.
    pub info: String,
    pub location: String,
    pub make_and_model: String,
    /// 3 idle, 4 processing, 5 stopped.
    pub state: i32,
    pub reasons: Vec<String>,
    pub message: String,
    pub accepting: bool,
    pub queued: i32,
    pub device_uri: String,
    pub is_default: bool,
}

impl Printer {
    /// What the list shows as the printer's name.
    pub fn title(&self) -> &str {
        if self.info.trim().is_empty() {
            &self.name
        } else {
            &self.info
        }
    }

    pub fn stopped(&self) -> bool {
        self.state == 5
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Job {
    pub id: i32,
    pub name: String,
    /// 3 pending, 4 held, 5 processing, 6 stopped, 7 canceled, 8 aborted, 9 completed.
    pub state: i32,
    pub user: String,
    pub kilobytes: i32,
    /// Seconds since the epoch.
    pub created: i64,
}

/// One printer default: the value now and the values the printer offers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Choice {
    pub default: Option<String>,
    pub supported: Vec<String>,
}

/// The defaults the options dialog edits; `print-quality` comes as its enum number.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Options {
    pub info: String,
    pub location: String,
    pub media: Choice,
    pub sides: Choice,
    pub color: Choice,
    pub quality: Choice,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Driver {
    /// What `lpadmin -m` takes.
    pub name: String,
    pub make: String,
    pub make_and_model: String,
}

pub struct Client {
    socket: PathBuf,
    user: String,
}

static REQUEST_ID: AtomicU32 = AtomicU32::new(1);

impl Client {
    pub fn new(user: &str) -> Self {
        Self {
            socket: PathBuf::from(SOCKET),
            user: user.to_owned(),
        }
    }

    /// A request with the operation attributes every one of them starts with.
    fn request(&self, operation: u16, printer_uri: &str) -> Message {
        self.request_to(operation, "printer-uri", printer_uri)
    }

    /// The same, with the target named by another attribute: `job-uri` for a job.
    fn request_to(&self, operation: u16, target: &str, uri: &str) -> Message {
        let mut message = Message::new(operation, REQUEST_ID.fetch_add(1, Ordering::Relaxed));
        message
            .add(
                tag::OPERATION,
                tag::CHARSET,
                "attributes-charset",
                texts(&["utf-8"]),
            )
            .add(
                tag::OPERATION,
                tag::LANGUAGE,
                "attributes-natural-language",
                texts(&["en"]),
            )
            .add(tag::OPERATION, tag::URI, target, texts(&[uri]))
            .add(
                tag::OPERATION,
                tag::NAME,
                "requesting-user-name",
                texts(&[self.user.as_str()]),
            );
        message
    }

    /// Sends a request and gives back the response of a successful one.
    pub fn send(&self, path: &str, request: &Message) -> Result<Message, Error> {
        let body = request.encode();
        let response = match self.post(path, &body, false)? {
            Reply::Body(body) => body,
            Reply::Unauthorized => match self.post(path, &body, true)? {
                Reply::Body(body) => body,
                Reply::Unauthorized => return Err(Error::Http(401)),
            },
        };

        let message = Message::decode(&response).map_err(Error::Decode)?;
        if message.code >= ipp::STATUS_ERROR {
            let text = message
                .get(tag::OPERATION, "status-message")
                .and_then(Attribute::text)
                .unwrap_or_default()
                .to_owned();
            return Err(Error::Ipp(message.code, text));
        }
        Ok(message)
    }

    fn post(&self, path: &str, body: &[u8], peer_cred: bool) -> Result<Reply, Error> {
        let mut stream = UnixStream::connect(&self.socket)?;
        stream.set_read_timeout(Some(TIMEOUT))?;
        stream.set_write_timeout(Some(TIMEOUT))?;

        let mut head = format!(
            "POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/ipp\r\n\
             Content-Length: {}\r\nConnection: close\r\n",
            body.len()
        );
        if peer_cred {
            head.push_str(&format!("Authorization: PeerCred {}\r\n", self.user));
        }
        head.push_str("\r\n");
        stream.write_all(head.as_bytes())?;
        stream.write_all(body)?;
        stream.flush()?;

        read_reply(BufReader::new(stream))
    }

    pub fn printers(&self) -> Result<Vec<Printer>, Error> {
        let mut request = self.request(op::CUPS_GET_PRINTERS, "ipp://localhost/");
        request.add(
            tag::OPERATION,
            tag::KEYWORD,
            "requested-attributes",
            texts(&[
                "printer-name",
                "printer-info",
                "printer-location",
                "printer-make-and-model",
                "printer-state",
                "printer-state-reasons",
                "printer-state-message",
                "printer-is-accepting-jobs",
                "printer-is-temporary",
                "printer-type",
                "queued-job-count",
                "device-uri",
            ]),
        );
        let response = match self.send("/", &request) {
            Ok(response) => response,
            // No printers at all.
            Err(Error::Ipp(ipp::STATUS_NOT_FOUND, _)) => return Ok(Vec::new()),
            Err(why) => return Err(why),
        };

        let default = self.default_printer()?;
        let mut printers: Vec<Printer> = response
            .groups(tag::PRINTER)
            .filter(|group| {
                let class = int(group, "printer-type").is_some_and(|t| t & PRINTER_TYPE_CLASS != 0);
                let temporary = group
                    .get("printer-is-temporary")
                    .and_then(Attribute::boolean)
                    .unwrap_or(false);
                !class && !temporary
            })
            .filter_map(|group| {
                let name = text(group, "printer-name")?;
                Some(Printer {
                    is_default: default.as_deref() == Some(name.as_str()),
                    info: text(group, "printer-info").unwrap_or_default(),
                    location: text(group, "printer-location").unwrap_or_default(),
                    make_and_model: text(group, "printer-make-and-model").unwrap_or_default(),
                    state: int(group, "printer-state").unwrap_or(3),
                    reasons: group
                        .get("printer-state-reasons")
                        .map(|reasons| {
                            reasons
                                .texts()
                                .filter(|reason| *reason != "none")
                                .map(str::to_owned)
                                .collect()
                        })
                        .unwrap_or_default(),
                    message: text(group, "printer-state-message").unwrap_or_default(),
                    accepting: group
                        .get("printer-is-accepting-jobs")
                        .and_then(Attribute::boolean)
                        .unwrap_or(true),
                    queued: int(group, "queued-job-count").unwrap_or(0),
                    device_uri: text(group, "device-uri").unwrap_or_default(),
                    name,
                })
            })
            .collect();
        printers.sort_by_key(|printer| printer.title().to_lowercase());
        Ok(printers)
    }

    pub fn default_printer(&self) -> Result<Option<String>, Error> {
        let mut request = self.request(op::CUPS_GET_DEFAULT, "ipp://localhost/");
        request.add(
            tag::OPERATION,
            tag::KEYWORD,
            "requested-attributes",
            texts(&["printer-name"]),
        );
        match self.send("/", &request) {
            Ok(response) => Ok(response
                .get(tag::PRINTER, "printer-name")
                .and_then(Attribute::text)
                .map(str::to_owned)),
            Err(Error::Ipp(ipp::STATUS_NOT_FOUND, _)) => Ok(None),
            Err(why) => Err(why),
        }
    }

    /// The jobs of a printer that are not done yet.
    pub fn jobs(&self, printer: &str) -> Result<Vec<Job>, Error> {
        let mut request = self.request(op::GET_JOBS, &printer_uri(printer));
        request
            .add(
                tag::OPERATION,
                tag::KEYWORD,
                "which-jobs",
                texts(&["not-completed"]),
            )
            .add(
                tag::OPERATION,
                tag::KEYWORD,
                "requested-attributes",
                texts(&[
                    "job-id",
                    "job-name",
                    "job-state",
                    "job-originating-user-name",
                    "job-k-octets",
                    "time-at-creation",
                ]),
            );
        let response = match self.send("/", &request) {
            Ok(response) => response,
            Err(Error::Ipp(ipp::STATUS_NOT_FOUND, _)) => return Ok(Vec::new()),
            Err(why) => return Err(why),
        };

        Ok(response
            .groups(tag::JOB)
            .filter_map(|group| {
                Some(Job {
                    id: int(group, "job-id")?,
                    name: text(group, "job-name").unwrap_or_default(),
                    state: int(group, "job-state").unwrap_or(3),
                    user: text(group, "job-originating-user-name").unwrap_or_default(),
                    kilobytes: int(group, "job-k-octets").unwrap_or(0),
                    created: int(group, "time-at-creation").map_or(0, i64::from),
                })
            })
            .collect())
    }

    /// Cancels a job of the user; another user's job takes the helper.
    pub fn cancel_job(&self, id: i32) -> Result<(), Error> {
        let request = self.request_to(
            op::CANCEL_JOB,
            "job-uri",
            &format!("ipp://localhost/jobs/{id}"),
        );
        self.send("/jobs/", &request).map(drop)
    }

    /// Prints CUPS's test page; returns the job id.
    pub fn print_test_page(&self, printer: &str, title: &str) -> Result<i32, Error> {
        let data = std::fs::read(TEST_PAGE)?;
        let mut request = self.request(op::PRINT_JOB, &printer_uri(printer));
        request
            .add(tag::OPERATION, tag::NAME, "job-name", texts(&[title]))
            .add(
                tag::OPERATION,
                tag::MIME_TYPE,
                "document-format",
                texts(&["application/octet-stream"]),
            );
        request.data = data;
        let response = self.send(&format!("/printers/{}", path_segment(printer)), &request)?;
        Ok(response
            .get(tag::JOB, "job-id")
            .and_then(Attribute::integer)
            .unwrap_or(0))
    }

    pub fn options(&self, printer: &str) -> Result<Options, Error> {
        let mut request = self.request(op::GET_PRINTER_ATTRIBUTES, &printer_uri(printer));
        request.add(
            tag::OPERATION,
            tag::KEYWORD,
            "requested-attributes",
            texts(&[
                "printer-info",
                "printer-location",
                "media-default",
                "media-supported",
                "sides-default",
                "sides-supported",
                "print-color-mode-default",
                "print-color-mode-supported",
                "print-quality-default",
                "print-quality-supported",
            ]),
        );
        let response = self.send("/", &request)?;
        let Some(group) = response.groups(tag::PRINTER).next() else {
            return Ok(Options::default());
        };

        let choice = |name: &str| Choice {
            default: values(group, &format!("{name}-default")).into_iter().next(),
            supported: values(group, &format!("{name}-supported")),
        };
        Ok(Options {
            info: text(group, "printer-info").unwrap_or_default(),
            location: text(group, "printer-location").unwrap_or_default(),
            media: choice("media"),
            sides: choice("sides"),
            color: choice("print-color-mode"),
            quality: choice("print-quality"),
        })
    }

    /// The drivers CUPS knows, sorted by make and model.
    pub fn drivers(&self) -> Result<Vec<Driver>, Error> {
        let mut request = self.request(op::CUPS_GET_PPDS, "ipp://localhost/");
        request.add(
            tag::OPERATION,
            tag::KEYWORD,
            "requested-attributes",
            texts(&["ppd-name", "ppd-make", "ppd-make-and-model"]),
        );
        let response = match self.send("/", &request) {
            Ok(response) => response,
            Err(Error::Ipp(ipp::STATUS_NOT_FOUND, _)) => return Ok(Vec::new()),
            Err(why) => return Err(why),
        };

        let mut drivers: Vec<Driver> = response
            .groups(tag::PRINTER)
            .filter_map(|group| {
                Some(Driver {
                    name: text(group, "ppd-name")?,
                    make: text(group, "ppd-make").unwrap_or_default(),
                    make_and_model: text(group, "ppd-make-and-model").unwrap_or_default(),
                })
            })
            .collect();
        drivers.sort_by_key(|driver| driver.make_and_model.to_lowercase());
        Ok(drivers)
    }

    /// Asks cupsd to announce printer and job events on the system bus for `lease` seconds;
    /// returns the subscription id.
    pub fn subscribe(&self, lease: i32) -> Result<i32, Error> {
        let mut request = self.request(op::CREATE_PRINTER_SUBSCRIPTIONS, "ipp://localhost/");
        request
            .add(
                tag::SUBSCRIPTION,
                tag::URI,
                "notify-recipient-uri",
                texts(&["dbus://"]),
            )
            .add(
                tag::SUBSCRIPTION,
                tag::KEYWORD,
                "notify-events",
                texts(EVENTS),
            )
            .add(
                tag::SUBSCRIPTION,
                tag::INTEGER,
                "notify-lease-duration",
                vec![Value::Integer(lease)],
            );
        let response = self.send("/", &request)?;
        response
            .get(tag::SUBSCRIPTION, "notify-subscription-id")
            .and_then(Attribute::integer)
            .ok_or(Error::Decode(ipp::DecodeError("no subscription id")))
    }

    pub fn renew(&self, subscription: i32, lease: i32) -> Result<(), Error> {
        let mut request = self.request(op::RENEW_SUBSCRIPTION, "ipp://localhost/");
        request
            .add(
                tag::OPERATION,
                tag::INTEGER,
                "notify-subscription-id",
                vec![Value::Integer(subscription)],
            )
            .add(
                tag::SUBSCRIPTION,
                tag::INTEGER,
                "notify-lease-duration",
                vec![Value::Integer(lease)],
            );
        self.send("/", &request).map(drop)
    }

    pub fn unsubscribe(&self, subscription: i32) -> Result<(), Error> {
        let mut request = self.request(op::CANCEL_SUBSCRIPTION, "ipp://localhost/");
        request.add(
            tag::OPERATION,
            tag::INTEGER,
            "notify-subscription-id",
            vec![Value::Integer(subscription)],
        );
        self.send("/", &request).map(drop)
    }
}

enum Reply {
    Body(Vec<u8>),
    Unauthorized,
}

fn read_reply(mut reader: impl BufRead) -> Result<Reply, Error> {
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let status: u16 = line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .ok_or(Error::Decode(ipp::DecodeError("no HTTP status line")))?;

    let mut length: Option<usize> = None;
    let mut chunked = false;
    let mut peer_cred = false;
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let header = line.trim_end();
        if header.is_empty() {
            break;
        }
        let Some((name, value)) = header.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match name.trim().to_ascii_lowercase().as_str() {
            "content-length" => length = value.parse().ok(),
            "transfer-encoding" => chunked = value.eq_ignore_ascii_case("chunked"),
            "www-authenticate" => peer_cred |= value.contains("PeerCred"),
            _ => {}
        }
    }

    let mut body = Vec::new();
    if chunked {
        loop {
            line.clear();
            reader.read_line(&mut line)?;
            let size = line.trim().split(';').next().unwrap_or_default();
            let size = usize::from_str_radix(size, 16)
                .map_err(|_| Error::Decode(ipp::DecodeError("a bad chunk size")))?;
            if size == 0 {
                break;
            }
            let start = body.len();
            body.resize(start + size, 0);
            reader.read_exact(&mut body[start..])?;
            line.clear();
            reader.read_line(&mut line)?;
        }
    } else if let Some(length) = length {
        body.resize(length, 0);
        reader.read_exact(&mut body)?;
    } else {
        reader.read_to_end(&mut body)?;
    }

    match status {
        200 => Ok(Reply::Body(body)),
        401 if peer_cred => Ok(Reply::Unauthorized),
        status => Err(Error::Http(status)),
    }
}

fn texts(values: &[&str]) -> Vec<Value> {
    values
        .iter()
        .map(|value| Value::Text((*value).to_owned()))
        .collect()
}

fn text(group: &Group, name: &str) -> Option<String> {
    group.get(name)?.text().map(str::to_owned)
}

fn int(group: &Group, name: &str) -> Option<i32> {
    group.get(name)?.integer()
}

/// Keywords as they are, enums as their numbers.
fn values(group: &Group, name: &str) -> Vec<String> {
    group
        .get(name)
        .map(|attribute| {
            attribute
                .values
                .iter()
                .filter_map(|value| match value {
                    Value::Text(text) => Some(text.clone()),
                    Value::Integer(number) => Some(number.to_string()),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn printer_uri(printer: &str) -> String {
    format!("ipp://localhost/printers/{}", path_segment(printer))
}

/// A printer name as a URI path segment.
fn path_segment(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies_read_with_a_length_chunks_or_to_the_end() {
        let plain = b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nabcdef";
        assert!(matches!(read_reply(&plain[..]).unwrap(), Reply::Body(b) if b == b"abc"));

        let chunked =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2;x\r\nde\r\n0\r\n\r\n";
        assert!(matches!(read_reply(&chunked[..]).unwrap(), Reply::Body(b) if b == b"abcde"));

        let open = b"HTTP/1.0 200 OK\r\n\r\nxyz";
        assert!(matches!(read_reply(&open[..]).unwrap(), Reply::Body(b) if b == b"xyz"));
    }

    #[test]
    fn a_peer_cred_challenge_asks_again_and_another_refusal_fails() {
        let challenge =
            b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: PeerCred\r\nContent-Length: 0\r\n\r\n";
        assert!(matches!(
            read_reply(&challenge[..]).unwrap(),
            Reply::Unauthorized
        ));

        let basic = b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"CUPS\"\r\nContent-Length: 0\r\n\r\n";
        assert!(matches!(read_reply(&basic[..]), Err(Error::Http(401))));

        let forbidden = b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n";
        assert!(matches!(read_reply(&forbidden[..]), Err(Error::Http(403))));
    }

    #[test]
    fn printer_names_go_into_the_uri_escaped() {
        assert_eq!(printer_uri("Office_1"), "ipp://localhost/printers/Office_1");
        assert_eq!(
            printer_uri("Офіс 2"),
            "ipp://localhost/printers/%D0%9E%D1%84%D1%96%D1%81%202"
        );
    }
}
