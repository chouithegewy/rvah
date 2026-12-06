//! Finding the session's X display when nobody named it.
//!
//! mpv draws into the app's window only through X11. A Wayland session
//! usually runs Xwayland, but not every launcher passes `DISPLAY` on (a
//! terminal started by the session's service manager, say). Started there,
//! the app would open a Wayland window and have nowhere to put the video.

use std::ffi::OsStr;

/// A socket in the X socket folder.
pub struct XSocket {
    /// Its file name, `X0` for display `:0`.
    pub name: String,
    /// Whether it is the person's own: another person's session is not ours
    /// to draw on.
    pub ours: bool,
}

/// The display to name when none is named in a Wayland session: the
/// lowest-numbered X socket of the person's own that `opens`. None when a
/// display is named already, and outside a Wayland session, where no window
/// was going to be opened on anybody's screen.
pub fn choose(
    named: Option<&OsStr>,
    wayland: bool,
    sockets: &[XSocket],
    opens: impl Fn(&str) -> bool,
) -> Option<String> {
    if !wayland || named.is_some_and(|name| !name.is_empty()) {
        return None;
    }
    let mut numbers: Vec<u32> = sockets
        .iter()
        .filter(|socket| socket.ours)
        .filter_map(|socket| socket.name.strip_prefix('X')?.parse().ok())
        .collect();
    numbers.sort_unstable();
    numbers
        .into_iter()
        .map(|number| format!(":{number}"))
        .find(|display| opens(display))
}

/// The sockets in the X socket folder.
pub fn sockets() -> Vec<XSocket> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    // Whose process this is, without another dependency for one number.
    let Ok(me) = std::fs::metadata("/proc/self").map(|own| own.uid()) else {
        return Vec::new();
    };
    let Ok(folder) = std::fs::read_dir("/tmp/.X11-unix") else {
        return Vec::new();
    };
    folder
        .flatten()
        .filter_map(|entry| {
            let about = entry.metadata().ok()?;
            about.file_type().is_socket().then(|| XSocket {
                name: entry.file_name().to_string_lossy().into_owned(),
                ours: about.uid() == me,
            })
        })
        .collect()
}

/// Whether an X connection to `display` can be made by this program: a
/// socket nobody listens on, or a server that wants a key the program was
/// not given, must not be forced on the window, which would then not open
/// at all.
pub fn opens(display: &str) -> bool {
    let Ok(xlib) = x11_dl::xlib::Xlib::open() else {
        return false;
    };
    let Ok(name) = std::ffi::CString::new(display) else {
        return false;
    };
    let connection = unsafe { (xlib.XOpenDisplay)(name.as_ptr()) };
    if connection.is_null() {
        return false;
    }
    unsafe { (xlib.XCloseDisplay)(connection) };
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn socket(name: &str, ours: bool) -> XSocket {
        XSocket {
            name: name.into(),
            ours,
        }
    }

    #[test]
    fn a_wayland_session_that_names_no_display_gets_its_own_x_socket() {
        let sockets = [socket("X1", true), socket("X0", true)];
        assert_eq!(
            choose(None, true, &sockets, |_| true).as_deref(),
            Some(":0"),
            "the lowest number first"
        );
        // An empty name is no name.
        assert_eq!(
            choose(Some(OsStr::new("")), true, &sockets, |_| true).as_deref(),
            Some(":0")
        );
    }

    #[test]
    fn a_display_that_is_named_is_left_alone() {
        let sockets = [socket("X0", true)];
        assert_eq!(
            choose(Some(OsStr::new(":3")), true, &sockets, |_| true),
            None
        );
    }

    #[test]
    fn outside_a_wayland_session_nothing_is_chosen() {
        // A console or a remote shell: no window was going to open anywhere.
        let sockets = [socket("X0", true)];
        assert_eq!(choose(None, false, &sockets, |_| true), None);
    }

    #[test]
    fn only_a_socket_of_ones_own_that_opens_is_chosen() {
        // Another person's display, a stale socket, and one that asks for a
        // key this program does not have: none is forced on the window.
        let sockets = [socket("X0", false), socket("X1", true), socket("X2", true)];
        assert_eq!(
            choose(None, true, &sockets, |d| d == ":2").as_deref(),
            Some(":2")
        );
        assert_eq!(choose(None, true, &sockets, |_| false), None);
        assert_eq!(choose(None, true, &[socket("X0", false)], |_| true), None);
    }

    #[test]
    fn names_that_are_not_displays_are_passed_over() {
        let sockets = [
            socket("X", true),
            socket("Xwayland", true),
            socket("x0", true),
        ];
        assert_eq!(choose(None, true, &sockets, |_| true), None);
    }
}
