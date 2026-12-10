use std::io;

/// Go `netutil.isPacketTooBig` (unix: `errors.Is(err, syscall.EMSGSIZE)`).
pub fn is_packet_too_big(err: &io::Error) -> bool {
    err.raw_os_error() == Some(libc::EMSGSIZE)
}

/// Go `netutil.IsTemporaryError`: whether the given error should be considered temporary.
///
/// Go asks the error for `Temporary()`; for system call errors that is
/// `EINTR || EMFILE || ENFILE || Timeout()` and `Timeout()` is `EAGAIN || EWOULDBLOCK ||
/// ETIMEDOUT`. Deadline errors are temporary timeouts as well.
pub fn is_temporary_error(err: &io::Error) -> bool {
    if let Some(code) = err.raw_os_error() {
        if code == libc::EINTR || code == libc::EMFILE || code == libc::ENFILE || errno_timeout(code) {
            return true;
        }
    } else if matches!(err.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) {
        return true;
    }
    is_packet_too_big(err)
}

/// Like [`is_temporary_error`] for errors returned by `accept`: Go's `net.OpError.Temporary`
/// additionally treats `ECONNRESET` and `ECONNABORTED` as temporary for the `accept` op.
pub fn is_temporary_accept_error(err: &io::Error) -> bool {
    if matches!(err.raw_os_error(), Some(c) if c == libc::ECONNRESET || c == libc::ECONNABORTED) {
        return true;
    }
    is_temporary_error(err)
}

fn errno_timeout(code: i32) -> bool {
    code == libc::EAGAIN || code == libc::EWOULDBLOCK || code == libc::ETIMEDOUT
}

/// Go `netutil.IsTimeout`: whether the given error is a timeout.
pub fn is_timeout(err: &io::Error) -> bool {
    match err.raw_os_error() {
        Some(code) => errno_timeout(code),
        None => matches!(err.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock),
    }
}
