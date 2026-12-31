//! Gets AI models from their authors' pages and checks them.

use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{RecvTimeoutError, channel},
    },
    thread,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use miniz_oxide::{
    DataFormat, MZFlush, MZStatus,
    inflate::stream::{InflateState, inflate},
};
use sha2::{Digest, Sha256};

use crate::{library, system};

/// A file of an AI model, and where it comes from. Models are never part of Latent itself.
#[derive(Clone, Copy)]
pub struct Source {
    pub url: &'static str,
    /// If the model is compressed inside of a larger file: from which byte on, and how many.
    pub packed: Option<(u64, u64)>,
    /// Size and checksum of the unpacked model.
    pub bytes: u64,
    pub sha256: &'static str,
    /// Below the folder for models.
    pub name: &'static str,
}

/// Where models and the few settings of the program itself are kept.
pub fn folder() -> Result<PathBuf> {
    system::own_folder().context("Found no folder for the AI model")
}

impl Source {
    pub fn path(&self) -> Result<PathBuf> {
        Ok(folder()?.join(self.name))
    }

    /// The file is on this computer. It was checked when it was downloaded.
    pub fn is_here(&self) -> bool {
        self.path()
            .and_then(|path| Ok(path.metadata()?.len()))
            .is_ok_and(|size| size == self.bytes)
    }

    pub fn download_bytes(&self) -> u64 {
        self.packed.map_or(self.bytes, |(_, bytes)| bytes)
    }

    /// Get the file. `progress` hears about the share that has arrived. An error soon after `stop` is set.
    pub fn download(&self, stop: &AtomicBool, progress: impl Fn(f32)) -> Result<()> {
        enum News {
            Arrived(f32),
            Done(Result<()>),
        }
        // Waiting for the network can't be interrupted, so that happens on a thread of its own. After `stop`
        // it ends by itself as soon as something arrives, or nothing does for too long.
        let (tx, rx) = channel();
        let (source, unwanted) = (*self, Arc::new(AtomicBool::new(false)));
        let is_unwanted = unwanted.clone();
        thread::spawn(move || {
            let result = source.fetch(&is_unwanted, |done| _ = tx.send(News::Arrived(done)));
            let _ = tx.send(News::Done(result));
        });
        loop {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(News::Arrived(done)) => progress(done),
                Ok(News::Done(result)) => return result,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => bail!(INTERRUPTED),
            }
            if stop.load(Ordering::Relaxed) {
                unwanted.store(true, Ordering::Relaxed);
                bail!(STOPPED);
            }
        }
    }

    fn fetch(&self, stop: &AtomicBool, progress: impl Fn(f32)) -> Result<()> {
        use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
        let source = self;
        let to = self.path()?;
        let folder = to.parent().context("Bad folder")?;
        std::fs::create_dir_all(folder)?;
        // They can have more than a gigabyte.
        library::remove_old_drafts(folder, |file| file == to);
        let tls = TlsConfig::builder()
            .provider(TlsProvider::NativeTls)
            .root_certs(RootCerts::PlatformVerifier)
            .build();
        let agent = ureq::Agent::config_builder()
            .tls_config(tls)
            .timeout_connect(Some(std::time::Duration::from_secs(20)))
            .timeout_recv_response(Some(std::time::Duration::from_secs(30)))
            // Starts again with everything that arrives, so slow lines are fine.
            .timeout_per_read(Some(SILENCE))
            .build()
            .new_agent();
        let mut request = agent.get(source.url);
        if let Some((start, bytes)) = source.packed {
            request = request.header("Range", format!("bytes={start}-{}", start + bytes - 1));
        }
        let mut response = request.call().context("Can't download the AI model")?;
        let got_all = response.status() != ureq::http::StatusCode::PARTIAL_CONTENT;
        let mut body = response.body_mut().as_reader();
        let mut reader: Box<dyn Read> = match source.packed {
            Some((start, bytes)) => {
                if got_all {
                    // The server doesn't do parts.
                    let mut before = Stoppable { from: body.by_ref().take(start), stop };
                    std::io::copy(&mut before, &mut std::io::sink()).context(INTERRUPTED)?;
                }
                Box::new(Unpack::new(body.take(bytes)))
            }
            None => Box::new(body),
        };

        let mut reader = Stoppable { from: &mut reader, stop };
        self.put(&to, |file| save_checked(&mut reader, file, source, progress))
    }

    /// Gives the file its name once `write` has made all of it. Until then it has one that nobody else uses:
    /// another window may be getting the same file.
    fn put(&self, to: &Path, write: impl FnOnce(&mut std::fs::File) -> Result<()>) -> Result<()> {
        let (part, mut file) = library::temporary(to)?;
        let result = write(&mut file).and_then(|()| Ok(file.sync_all()?));
        drop(file);
        let result = result.and_then(|()| match std::fs::rename(&part, to) {
            // Another window was faster and uses it already.
            Err(_) if self.is_here() => Ok(std::fs::remove_file(&part)?),
            result => Ok(result?),
        });
        if result.is_err() {
            let _ = std::fs::remove_file(&part);
        }
        result
    }
}

impl Source {
    /// Use a file that the user has already. It stays where it is.
    pub fn take(&self, from: &Path, progress: impl Fn(f32)) -> Result<()> {
        ensure!(from.metadata()?.len() == self.bytes, WRONG_FILE);
        save_checked(&mut std::fs::File::open(from)?, &mut std::io::sink(), self, progress)
            .context(WRONG_FILE)?;
        let to = self.path()?;
        std::fs::create_dir_all(to.parent().context("Bad folder")?)?;
        if to.exists() {
            std::fs::remove_file(&to)?; // An incomplete one, or nobody would have asked.
        }
        // A second name for the same file takes no space. That doesn't work across drives.
        if std::fs::hard_link(from, &to).is_err() {
            let mut from = std::fs::File::open(from)?;
            self.put(&to, |file| save_checked(&mut from, file, self, |_| ()))?;
        }
        Ok(())
    }
}

const WRONG_FILE: &str = "This isn't the file that is needed";
const INTERRUPTED: &str = "The download of the AI model was interrupted";
const STOPPED: &str = "Stopped";

/// When nothing arrives for so long, the connection is lost.
const SILENCE: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 60 });

/// Fails once `stop` is set.
struct Stoppable<'a, R> {
    from: R,
    stop: &'a AtomicBool,
}

impl<R: Read> Read for Stoppable<'_, R> {
    fn read(&mut self, to: &mut [u8]) -> std::io::Result<usize> {
        if self.stop.load(Ordering::Relaxed) {
            return Err(std::io::Error::other(STOPPED));
        }
        self.from.read(to)
    }
}

fn save_checked(
    from: &mut dyn Read,
    to: &mut dyn Write,
    source: &Source,
    progress: impl Fn(f32),
) -> Result<()> {
    let mut from = from.take(source.bytes + 1);
    let mut hash = Sha256::new();
    let (mut done, mut chunk) = (0, vec![0; 1 << 18]);
    loop {
        let read = from.read(&mut chunk).context(INTERRUPTED)?;
        if read == 0 {
            break;
        }
        to.write_all(&chunk[..read])?;
        hash.update(&chunk[..read]);
        done += read as u64;
        progress(done as f32 / source.bytes as f32);
    }
    let hash: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    ensure!(hash == source.sha256, "The downloaded AI model is damaged");
    Ok(())
}

/// Unpacks a file from inside a ZIP file while it arrives.
struct Unpack<R> {
    from: R,
    state: Box<InflateState>,
    chunk: Vec<u8>,
    /// The part of `chunk` that wasn't unpacked yet.
    waiting: std::ops::Range<usize>,
}

impl<R: Read> Unpack<R> {
    fn new(from: R) -> Self {
        Self {
            from,
            state: InflateState::new_boxed(DataFormat::Raw),
            chunk: vec![0; 1 << 16],
            waiting: 0..0,
        }
    }
}

impl<R: Read> Read for Unpack<R> {
    fn read(&mut self, to: &mut [u8]) -> std::io::Result<usize> {
        loop {
            if self.waiting.is_empty() {
                self.waiting = 0..self.from.read(&mut self.chunk)?;
            }
            let ended = self.waiting.is_empty();
            let packed = &self.chunk[self.waiting.clone()];
            let step = inflate(&mut self.state, packed, to, MZFlush::None);
            self.waiting.start += step.bytes_consumed;
            match step.status {
                _ if step.bytes_written > 0 || to.is_empty() => return Ok(step.bytes_written),
                Ok(MZStatus::StreamEnd) => return Ok(0),
                Ok(_) if !ended => {}
                _ => return Err(std::io::ErrorKind::InvalidData.into()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{net::TcpListener, time::Instant};

    fn checksum(data: &[u8]) -> String {
        Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Sends `data` to whoever asks: the first half, then the rest after so long.
    fn serve(data: &'static [u8], pauses: Vec<Duration>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/model", listener.local_addr().unwrap());
        thread::spawn(move || {
            for pause in pauses {
                let mut to = listener.accept().unwrap().0;
                thread::spawn(move || {
                    let mut ask = [0; 4096];
                    let _ = to.read(&mut ask);
                    let _ = write!(to, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", data.len());
                    let (first, rest) = data.split_at(data.len() / 2);
                    let _ = to.write_all(first);
                    thread::sleep(pause);
                    let _ = to.write_all(rest);
                });
            }
        });
        url
    }

    /// A folder of its own, and a file for it. An absolute name keeps away from the real models.
    fn local(name: &str, data: &[u8], url: String) -> (PathBuf, Source) {
        let folder = std::env::temp_dir().join(format!("latent-models-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let name = folder.join("model.onnx").to_str().unwrap().to_owned().leak();
        let sha256 = checksum(data).leak();
        (folder, Source { url: url.leak(), packed: None, bytes: data.len() as u64, sha256, name })
    }

    fn files(folder: &Path) -> usize {
        folder.read_dir().unwrap().count()
    }

    fn data() -> &'static [u8] {
        (0..600_000u32).map(|i| ((i * i) >> 7) as u8).collect::<Vec<_>>().leak()
    }

    #[test]
    fn two_downloads_of_one_model_do_not_get_in_each_others_way() {
        let data = data();
        let pauses = vec![Duration::from_millis(500), Duration::from_millis(100)];
        let (folder, source) = local("two", data, serve(data, pauses));
        let go = AtomicBool::new(false);
        thread::scope(|scope| {
            let first = scope.spawn(|| source.download(&go, |_| ()));
            thread::sleep(Duration::from_millis(200));
            source.download(&go, |_| ()).unwrap();
            assert!(std::fs::read(folder.join("model.onnx")).unwrap() == data);
            first.join().unwrap().unwrap();
        });
        assert!(std::fs::read(folder.join("model.onnx")).unwrap() == data);
        assert_eq!(files(&folder), 1);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn downloads_end_when_the_line_is_dead_or_the_user_stops_them() {
        let data = data();
        let long = Duration::from_secs(8);
        let (folder, source) = local("dead", data, serve(data, vec![long, long]));
        let start = Instant::now();
        assert!(source.download(&AtomicBool::new(false), |_| ()).is_err());
        assert!(start.elapsed() < Duration::from_secs(5));
        let (start, stop) = (Instant::now(), AtomicBool::new(false));
        let error = source.download(&stop, |_| stop.store(true, Ordering::Relaxed)).unwrap_err();
        assert!(error.to_string() == STOPPED && start.elapsed() < Duration::from_millis(900));
        // The rest of it notices, too.
        while files(&folder) > 0 {
            assert!(start.elapsed() < Duration::from_secs(5));
            thread::sleep(Duration::from_millis(20));
        }
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn packed_models_are_unpacked_and_checked() {
        let data: Vec<u8> = (0..300_000u32).map(|i| ((i * i) >> 7) as u8).collect();
        let packed = miniz_oxide::deflate::compress_to_vec(&data, 6);
        let hash = |data: &[u8]| -> String {
            Sha256::digest(data)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect()
        };
        let source = |sha256: String| Source {
            bytes: data.len() as u64,
            sha256: sha256.leak(),
            url: "",
            packed: None,
            name: "",
        };
        let save = |packed: &[u8], source: &Source| {
            let mut out = Vec::new();
            save_checked(&mut Unpack::new(packed), &mut out, source, |_| ()).map(|()| out)
        };
        let right = source(hash(&data));
        assert_eq!(save(&packed, &right).unwrap(), data);
        assert!(save(&packed[..packed.len() / 2], &right).is_err());
        assert!(save(&data, &right).is_err());
        assert!(save(&packed, &source(hash(b"another file"))).is_err());
    }
}
