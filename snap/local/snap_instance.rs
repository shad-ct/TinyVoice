// Snap-only local single-instance bridge; no unrestricted session-bus service.
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command { Toggle, Cancel, Show }
impl Command {
    fn byte(self) -> u8 { match self { Self::Toggle => b't', Self::Cancel => b'c', Self::Show => b'o' } }
    fn decode(b: u8) -> Option<Self> { match b { b't' => Some(Self::Toggle), b'c' => Some(Self::Cancel), b'o' => Some(Self::Show), _ => None } }
    fn from_args() -> Self {
        if std::env::args().any(|a| a == "--toggle-dictation") { Self::Toggle }
        else if std::env::args().any(|a| a == "--cancel-dictation") { Self::Cancel }
        else { Self::Show }
    }
}
pub struct Bridge { _lock: File, listener: UnixListener, path: PathBuf }
impl Drop for Bridge { fn drop(&mut self) { let _ = fs::remove_file(&self.path); } }
impl Bridge {
    pub fn start(self, callback: impl Fn(Command) + Send + 'static) {
        thread::spawn(move || {
            for incoming in self.listener.incoming() {
                let Ok(mut stream) = incoming else { continue };
                let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
                let mut byte = [0];
                if stream.read_exact(&mut byte).is_ok() {
                    if let Some(cmd) = Command::decode(byte[0]) { callback(cmd); }
                }
            }
        });
    }
}
pub fn prepare() -> io::Result<Option<Bridge>> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").ok_or_else(|| io::Error::other("Missing private SNAP runtime directory"))?;
    prepare_in(&PathBuf::from(runtime).join("tinyvoice-ipc"), Command::from_args())
}
fn prepare_in(dir: &Path, command: Command) -> io::Result<Option<Bridge>> {
    fs::create_dir_all(dir)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    let path = dir.join("instance.sock");
    let lock = OpenOptions::new().create(true).truncate(false).read(true).write(true).open(dir.join("instance.lock"))?;
    match lock.try_lock() {
        Ok(()) => {
            match fs::remove_file(&path) { Ok(()) => {}, Err(e) if e.kind() == io::ErrorKind::NotFound => {}, Err(e) => return Err(e) }
            let listener = UnixListener::bind(&path)?;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
            Ok(Some(Bridge { _lock: lock, listener, path }))
        }
        Err(TryLockError::WouldBlock) => {
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                match UnixStream::connect(&path) {
                    Ok(mut stream) => { stream.write_all(&[command.byte()])?; return Ok(None); }
                    Err(e) if Instant::now() < deadline && matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused) => thread::sleep(Duration::from_millis(50)),
                    Err(e) => return Err(e),
                }
            }
        }
        Err(TryLockError::Error(e)) => Err(e),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn forwards_all_commands_and_recovers_stale_endpoint() {
        let dir = std::env::temp_dir().join(format!("tvs-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let primary = prepare_in(&dir, Command::Show).unwrap().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        primary.start(move |cmd| { tx.send(cmd).unwrap(); });
        for command in [Command::Toggle, Command::Cancel, Command::Show] {
            assert!(prepare_in(&dir, command).unwrap().is_none());
            assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), command);
        }
        // A separate directory simulates a stale socket after process termination.
        let stale = dir.join("stale"); fs::create_dir_all(&stale).unwrap();
        drop(UnixListener::bind(stale.join("instance.sock")).unwrap());
        assert!(prepare_in(&stale, Command::Show).unwrap().is_some());
        let _ = fs::remove_dir_all(dir);
    }
}
