//! Asks the desktop on Linux to show one of its windows, by way of its "portal".

use std::collections::HashMap;
use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{OwnedValue, Value};

type Options = HashMap<&'static str, Value<'static>>;
/// 0 if it was done, 1 if the user decided against it, and what came of it.
type Answer = (u32, HashMap<String, OwnedValue>);

/// Waits for the user. The options for the call are begun already.
pub(crate) fn ask(kind: &str, call: impl FnOnce(&Proxy, Options) -> zbus::Result<()>) -> io::Result<Answer> {
    static NUMBER: AtomicU32 = AtomicU32::new(0);
    let missing = |error: zbus::Error| io::Error::other(format!("this desktop has no window for that ({error})"));
    let bus = Connection::session().map_err(missing)?;
    let token = format!("ggbrowser{}_{}", std::process::id(), NUMBER.fetch_add(1, Ordering::Relaxed));
    let sender = bus.unique_name().map(|name| name.trim_start_matches(':').replace('.', "_")).unwrap_or_default();
    const PORTAL: &str = "org.freedesktop.portal.Desktop";
    // Listens before it asks, or a fast answer is lost.
    let path = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");
    let request = Proxy::new(&bus, PORTAL, path, "org.freedesktop.portal.Request").map_err(missing)?;
    let mut answers = request.receive_signal("Response").map_err(missing)?;
    let kind = format!("org.freedesktop.portal.{kind}");
    let portal = Proxy::new(&bus, PORTAL, "/org/freedesktop/portal/desktop", kind).map_err(missing)?;
    call(&portal, HashMap::from([("handle_token", Value::from(token))])).map_err(missing)?;
    match answers.next() {
        Some(answer) => answer.body().deserialize().map_err(missing),
        None => Ok((1, HashMap::new())),
    }
}

/// The path of `file:///a%20b`.
pub(crate) fn from_address(address: &str) -> Option<PathBuf> {
    let mut rest = address.strip_prefix("file://")?.bytes();
    let mut path = Vec::new();
    while let Some(byte) = rest.next() {
        path.push(match byte {
            b'%' => {
                let digit = |byte: u8| (byte as char).to_digit(16);
                (digit(rest.next()?)? * 16 + digit(rest.next()?)?) as u8
            }
            byte => byte,
        });
    }
    path.starts_with(b"/").then(|| OsString::from_vec(path).into())
}

/// The opposite.
pub(crate) fn address_of(path: &Path) -> String {
    let mut address = String::from("file://");
    for byte in path.as_os_str().as_bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => address.push(*byte as char),
            byte => address.push_str(&format!("%{byte:02X}")),
        }
    }
    address
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        assert_eq!(from_address("file:///a%20b/%C3%A4"), Some("/a b/ä".into()));
        for bad in ["file://host/a", "http://a/b", "file:///a%2", "file:///a%zz"] {
            assert_eq!(from_address(bad), None, "{bad}");
        }
        let odd = PathBuf::from(OsString::from_vec(b"/a b/\xff%20?#;\n".to_vec()));
        assert_eq!(address_of(&odd), "file:///a%20b/%FF%2520%3F%23%3B%0A");
        assert_eq!(from_address(&address_of(&odd)), Some(odd));
    }
}
