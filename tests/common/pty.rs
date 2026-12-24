use std::{
    fs::File,
    io::{Error, Read, Write},
    mem,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::process::CommandExt,
    },
    process::{Child, Command, Output, Stdio},
    ptr::null_mut,
    time::Instant,
};

pub struct Pty {
    child: Option<Child>,
    master: Option<File>,
    pub output: String,
}

impl Pty {
    pub fn start(mut command: Command, rows: u16, columns: u16, shared_stderr: bool) -> Self {
        let (mut master, mut slave) = (-1, -1);
        let mut size = libc::winsize {
            ws_row: rows,
            ws_col: columns,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // libc 0.2.191 takes *const winsize on Linux and *mut winsize on macOS.
        let rc = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                null_mut(),
                null_mut(),
                &raw mut size,
            )
        };
        assert_eq!(rc, 0, "{}", Error::last_os_error());
        let (master, tty) = unsafe { (File::from_raw_fd(master), File::from_raw_fd(slave)) };
        let stdin = tty.try_clone().unwrap();
        let stdout = tty.try_clone().unwrap();
        let stderr = shared_stderr
            .then_some(tty)
            .map_or_else(Stdio::piped, Stdio::from);
        command.stdin(stdin).stdout(stdout).stderr(stderr);
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(Error::last_os_error());
                }
                Ok(())
            });
        }
        Self {
            child: Some(command.spawn().unwrap()),
            master: Some(master),
            output: String::new(),
        }
    }

    pub fn until(&mut self, deadline: Instant, ready: impl Fn(&str) -> bool) -> bool {
        let master = self.master.as_mut().unwrap();
        while !ready(&self.output) {
            assert!(
                Instant::now() < deadline,
                "PTY timed out: {:?}",
                self.output
            );
            let mut poll = libc::pollfd {
                fd: master.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            if unsafe { libc::poll(&mut poll, 1, 50) } > 0 {
                let mut buffer = [0; 16384];
                match master.read(&mut buffer) {
                    Ok(0) => return false,
                    Ok(count) => self
                        .output
                        .push_str(&String::from_utf8_lossy(buffer.get(..count).unwrap())),
                    Err(error) if error.raw_os_error() == Some(libc::EIO) => return false,
                    Err(error) => assert_eq!(error.raw_os_error(), Some(libc::EIO), "{error}"),
                }
            }
            if self.child.as_mut().unwrap().try_wait().unwrap().is_some() {
                return ready(&self.output);
            }
        }
        true
    }

    pub fn send(&mut self, keys: &[u8]) {
        self.master.as_mut().unwrap().write_all(keys).unwrap();
    }

    pub fn finish(mut self) -> (Output, String) {
        let output = self.child.take().unwrap().wait_with_output().unwrap();
        (output, mem::take(&mut self.output))
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        // A session leader may still be draining the slave during exit.
        drop(self.master.take());
        if let Some(child) = &mut self.child {
            drop(child.kill());
            drop(child.wait());
        }
    }
}
