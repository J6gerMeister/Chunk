//! Small OS boundary: pipe readiness, and cooperative shutdown of a child PID.
use std::io::{self, Read};

#[cfg(windows)]
pub(super) trait Pipe: Read + std::os::windows::io::AsRawHandle {}
#[cfg(windows)]
impl<T: Read + std::os::windows::io::AsRawHandle> Pipe for T {}
#[cfg(unix)]
pub(super) trait Pipe: Read + std::os::fd::AsRawFd {}
#[cfg(unix)]
impl<T: Read + std::os::fd::AsRawFd> Pipe for T {}

#[cfg(windows)]
pub(super) fn read_available(pipe: &mut impl Pipe, buffer: &mut [u8]) -> io::Result<Option<usize>> {
    use std::{ffi::c_void, ptr::null_mut};
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn PeekNamedPipe(
            pipe: *mut c_void,
            buffer: *mut c_void,
            size: u32,
            read: *mut u32,
            available: *mut u32,
            remaining: *mut u32,
        ) -> i32;
    }
    let mut available = 0;
    // SAFETY: handle remains owned by the worker and available is writable. No
    // other reader operates on this pipe; Read only consumes reported bytes.
    let result = unsafe {
        PeekNamedPipe(
            pipe.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            &mut available,
            null_mut(),
        )
    };
    if result == 0 {
        let error = io::Error::last_os_error();
        return if matches!(error.raw_os_error(), Some(109 | 233)) {
            Ok(Some(0))
        } else {
            Err(error)
        };
    }
    if available == 0 {
        return Ok(None);
    }
    let count = buffer.len().min(available as usize);
    pipe.read(&mut buffer[..count]).map(Some)
}

#[cfg(unix)]
pub(super) fn read_available(pipe: &mut impl Pipe, buffer: &mut [u8]) -> io::Result<Option<usize>> {
    #[repr(C)]
    struct PollFd {
        fd: i32,
        events: i16,
        revents: i16,
    }
    #[cfg(target_os = "macos")]
    type PollCount = u32;
    #[cfg(not(target_os = "macos"))]
    type PollCount = usize;
    unsafe extern "C" {
        fn poll(fds: *mut PollFd, count: PollCount, timeout: i32) -> i32;
    }
    let mut fd = PollFd {
        fd: pipe.as_raw_fd(),
        events: 1,
        revents: 0,
    }; // POLLIN
    // SAFETY: one valid pollfd, timeout zero. This worker exclusively reads it.
    let result = unsafe { poll(&mut fd, 1, 0) };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    if result == 0 {
        return Ok(None);
    }
    if fd.revents & 32 != 0 {
        return Err(io::Error::other("Output pipe descriptor is invalid"));
    } // POLLNVAL
    // POLLIN, POLLHUP or POLLERR: drain any remaining bytes, then read EOF.
    if fd.revents & (1 | 8 | 16) != 0 {
        pipe.read(buffer).map(Some)
    } else {
        Ok(None)
    }
}

#[cfg(unix)]
pub(super) fn graceful_stop(pid: u32) -> io::Result<bool> {
    unsafe extern "C" {
        fn kill(pid: i32, signal: i32) -> i32;
    }
    let pid = i32::try_from(pid).map_err(|_| io::Error::other("Invalid child PID"))?;
    if pid <= 0 {
        return Err(io::Error::other("Refusing to signal a process group"));
    }
    // SAFETY: positive PID belongs to our still-unreaped child. SIGTERM is 15 on
    // supported Linux/macOS targets; no shell or external utility is invoked.
    if unsafe { kill(pid, 15) } == 0 {
        Ok(true)
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(windows)]
pub(super) fn graceful_stop(pid: u32) -> io::Result<bool> {
    use std::ffi::c_void;
    type Window = *mut c_void;
    #[link(name = "user32")]
    unsafe extern "system" {
        fn EnumWindows(
            callback: unsafe extern "system" fn(Window, isize) -> i32,
            data: isize,
        ) -> i32;
        fn GetWindowThreadProcessId(window: Window, pid: *mut u32) -> u32;
        fn PostMessageW(window: Window, message: u32, wparam: usize, lparam: isize) -> i32;
    }
    struct Request {
        pid: u32,
        sent: bool,
        error: Option<io::Error>,
    }
    unsafe extern "system" fn close(window: Window, data: isize) -> i32 {
        // SAFETY: EnumWindows invokes synchronously with our live Request pointer.
        let request = unsafe { &mut *(data as *mut Request) };
        let mut owner = 0;
        // SAFETY: window supplied by EnumWindows; owner has writable storage.
        unsafe {
            GetWindowThreadProcessId(window, &mut owner);
        }
        if owner == request.pid {
            // WM_CLOSE requests the normal window shutdown path. It is posted,
            // never sent synchronously to a possibly hung window procedure.
            if unsafe { PostMessageW(window, 0x0010, 0, 0) } != 0 {
                request.sent = true;
            } else {
                request.error = Some(io::Error::last_os_error());
            }
        }
        1
    }
    let mut request = Request {
        pid,
        sent: false,
        error: None,
    };
    // SAFETY: callback matches WNDENUMPROC; request lives for the entire call.
    if unsafe { EnumWindows(close, &mut request as *mut Request as isize) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if request.sent {
        Ok(true)
    } else if let Some(error) = request.error {
        Err(error)
    } else {
        Ok(false)
    }
}
