//! Many M4A files keep their index at the end, so a read far past the main download starts a second.

use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::StreamExt;
use still_rest::{ApiError, ByteStream, Client};

const JUMP_DISTANCE: u64 = 512 * 1024;
const RETRIES: u32 = 8;

fn cache_dir() -> PathBuf {
    let mut dir = glib::user_cache_dir();
    dir.push("still");
    dir.push("tracks");
    dir
}

pub fn clear_all() {
    let _ = std::fs::remove_dir_all(cache_dir());
}

struct Fetch {
    id: u64,
    main: bool,
    position: Arc<AtomicU64>,
    task: tokio::task::AbortHandle,
}

#[derive(Default)]
struct Inner {
    ranges: Vec<(u64, u64)>,
    fetches: Vec<Fetch>,
    next_id: u64,
    failed: bool,
}

pub struct TrackCache {
    pub guide_id: String,
    pub size: u64,
    url: String,
    path: PathBuf,
    file: File,
    client: Client,
    inner: Mutex<Inner>,
}

pub enum OpenError {
    Unreachable(ApiError),
    Uncacheable(String),
}

impl From<String> for OpenError {
    fn from(e: String) -> Self {
        OpenError::Uncacheable(e)
    }
}

impl TrackCache {
    pub async fn open(client: Client, guide_id: &str, url: &str) -> Result<Arc<Self>, OpenError> {
        let (size, stream) = {
            let (client, url) = (client.clone(), url.to_string());
            crate::retry::persist(move || {
                let (client, url) = (client.clone(), url.clone());
                async move { client.open_range(&url, 0).await }
            })
            .await
            .map_err(|e| match e {
                ApiError::Unreachable(_) => OpenError::Unreachable(e),
                _ => OpenError::Uncacheable(e.to_string()),
            })?
        };
        let size = size.filter(|&s| s > 0).ok_or_else(|| "the server didn't give the file's size".to_string())?;
        let dir = cache_dir();
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let name: String = guide_id.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
        let path = dir.join(format!("{name}-{}", glib_random()));
        let file = File::options().read(true).write(true).create(true).truncate(true).open(&path).map_err(|e| e.to_string())?;
        file.set_len(size).map_err(|e| e.to_string())?;
        let cache = Arc::new(Self {
            guide_id: guide_id.to_string(),
            size,
            url: url.to_string(),
            path,
            file,
            client,
            inner: Mutex::new(Inner::default()),
        });
        cache.start_fetch(0, true, Some(stream));
        Ok(cache)
    }

    pub fn available_from(&self, position: u64) -> u64 {
        let inner = self.inner.lock().unwrap();
        inner
            .ranges
            .iter()
            .find(|(start, end)| *start <= position && position < *end)
            .map_or(0, |(_, end)| end - position)
    }

    /// Callers estimate `position` from a time, so a range starting slightly later counts.
    pub fn downloaded_end(&self, position: u64) -> Option<u64> {
        let slack = self.size / 50;
        let inner = self.inner.lock().unwrap();
        inner.ranges.iter().find(|(start, end)| *start <= position + slack && position < *end).map(|(_, end)| *end)
    }

    pub fn is_complete(&self) -> bool {
        self.available_from(0) == self.size
    }

    pub fn has_failed(&self) -> bool {
        let inner = self.inner.lock().unwrap();
        inner.failed && inner.fetches.is_empty()
    }

    pub fn read_at(&self, position: u64, len: usize) -> std::io::Result<Vec<u8>> {
        let mut buffer = vec![0; len];
        self.file.read_exact_at(&mut buffer, position)?;
        Ok(buffer)
    }

    pub fn ensure(self: &Arc<Self>, position: u64) {
        if position >= self.size || self.available_from(position) > 0 {
            return;
        }
        {
            let mut inner = self.inner.lock().unwrap();
            let near = inner.fetches.iter().any(|f| {
                let at = f.position.load(Ordering::Relaxed);
                at <= position && position - at < JUMP_DISTANCE
            });
            if near {
                return;
            }
            inner.fetches.retain(|f| {
                if !f.main {
                    f.task.abort();
                }
                f.main
            });
        }
        self.start_fetch(position, false, None);
    }

    fn start_fetch(self: &Arc<Self>, start: u64, main: bool, opened: Option<ByteStream>) {
        let position = Arc::new(AtomicU64::new(start));
        let id = {
            let mut inner = self.inner.lock().unwrap();
            inner.next_id += 1;
            inner.next_id
        };
        let weak = Arc::downgrade(self);
        let at = position.clone();
        let task = crate::runtime().spawn(async move {
            let mut opened = opened;
            let mut failures = 0;
            loop {
                let Some(cache) = weak.upgrade() else { return };
                let from = at.load(Ordering::Relaxed);
                let skip = cache.available_from(from);
                if from + skip >= cache.size {
                    break;
                }
                let from = from + skip;
                at.store(from, Ordering::Relaxed);
                let stream = match opened.take() {
                    Some(stream) if skip == 0 => Ok(stream),
                    _ => cache.client.open_range(&cache.url, from).await.map(|(_, s)| s),
                };
                drop(cache);
                let result = match stream {
                    Ok(stream) => fill(&weak, &at, stream).await,
                    Err(e) => Err(e.to_string()),
                };
                match result {
                    Ok(()) => failures = 0,
                    Err(e) => {
                        failures += 1;
                        eprintln!("[cache] download at byte {} failed ({failures}/{RETRIES}): {e}", at.load(Ordering::Relaxed));
                        if failures >= RETRIES {
                            if let Some(cache) = weak.upgrade() {
                                cache.inner.lock().unwrap().failed = true;
                            }
                            break;
                        }
                        tokio::time::sleep(Duration::from_secs(1 << failures.min(5))).await;
                    }
                }
            }
            if let Some(cache) = weak.upgrade() {
                cache.inner.lock().unwrap().fetches.retain(|f| f.id != id);
            }
        });
        self.inner.lock().unwrap().fetches.push(Fetch { id, main, position, task: task.abort_handle() });
    }

    fn record(&self, start: u64, end: u64) {
        let mut inner = self.inner.lock().unwrap();
        inner.ranges.push((start, end));
        inner.ranges.sort_unstable();
        let mut merged: Vec<(u64, u64)> = Vec::with_capacity(inner.ranges.len());
        for &(s, e) in &inner.ranges {
            match merged.last_mut() {
                Some(last) if s <= last.1 => last.1 = last.1.max(e),
                _ => merged.push((s, e)),
            }
        }
        inner.ranges = merged;
    }
}

async fn fill(cache: &std::sync::Weak<TrackCache>, at: &AtomicU64, mut stream: ByteStream) -> Result<(), String> {
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| e.to_string())?;
        let Some(cache) = cache.upgrade() else { return Ok(()) };
        let from = at.load(Ordering::Relaxed);
        let len = (chunk.len() as u64).min(cache.size.saturating_sub(from));
        cache.file.write_all_at(&chunk[..len as usize], from).map_err(|e| e.to_string())?;
        cache.record(from, from + len);
        at.store(from + len, Ordering::Relaxed);
        let held = cache.available_from(from + len);
        if from + len >= cache.size || held > 0 {
            return Ok(());
        }
    }
    let done = cache.upgrade().is_none_or(|c| at.load(Ordering::Relaxed) >= c.size);
    if done { Ok(()) } else { Err("the download ended early".into()) }
}

fn glib_random() -> u32 {
    glib::random_int()
}

impl Drop for TrackCache {
    fn drop(&mut self) {
        for fetch in &self.inner.lock().unwrap().fetches {
            fetch.task.abort();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}
