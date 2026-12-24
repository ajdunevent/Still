use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use gst::glib;
use gst::prelude::*;
use gst::subclass::prelude::*;
use gst_base::prelude::*;
use gst_base::subclass::prelude::*;
use gstreamer as gst;
use gstreamer_base as gst_base;

use crate::cache::TrackCache;

pub const PROTOCOL: &str = "stillcache";
const STALL: Duration = Duration::from_millis(250);
const RESUME_SECS: f64 = 8.0;

mod imp {
    use super::*;

    #[derive(Default)]
    struct State {
        cache: Option<Arc<TrackCache>>,
        secs: f64,
        uri: Option<String>,
        flushing: bool,
        abandoned: bool,
        /// End of the last read. Tells playback from a demuxer's scattered seek reads.
        last_end: u64,
    }

    #[derive(Default)]
    pub struct CacheSrc {
        state: Mutex<State>,
        wake: Condvar,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for CacheSrc {
        const NAME: &'static str = "StillCacheSrc";
        type Type = super::CacheSrc;
        type ParentType = gst_base::BaseSrc;
        type Interfaces = (gst::URIHandler,);
    }

    impl ObjectImpl for CacheSrc {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_format(gst::Format::Bytes);
            obj.set_blocksize(64 * 1024);
        }
    }

    impl GstObjectImpl for CacheSrc {}

    impl ElementImpl for CacheSrc {
        fn metadata() -> Option<&'static gst::subclass::ElementMetadata> {
            static META: std::sync::LazyLock<gst::subclass::ElementMetadata> = std::sync::LazyLock::new(|| {
                gst::subclass::ElementMetadata::new("Still track cache", "Source", "Reads a downloading track", "Still")
            });
            Some(&META)
        }

        fn pad_templates() -> &'static [gst::PadTemplate] {
            static PADS: std::sync::LazyLock<Vec<gst::PadTemplate>> = std::sync::LazyLock::new(|| {
                vec![gst::PadTemplate::new("src", gst::PadDirection::Src, gst::PadPresence::Always, &gst::Caps::new_any())
                    .expect("valid pad template")]
            });
            PADS.as_ref()
        }
    }

    impl BaseSrcImpl for CacheSrc {
        fn start(&self) -> Result<(), gst::ErrorMessage> {
            if self.state.lock().unwrap().cache.is_some() {
                Ok(())
            } else {
                Err(gst::error_msg!(gst::ResourceError::OpenRead, ["No track to read"]))
            }
        }

        fn is_seekable(&self) -> bool {
            true
        }

        fn size(&self) -> Option<u64> {
            self.state.lock().unwrap().cache.as_ref().map(|c| c.size)
        }

        fn unlock(&self) -> Result<(), gst::ErrorMessage> {
            self.state.lock().unwrap().flushing = true;
            self.wake.notify_all();
            Ok(())
        }

        fn unlock_stop(&self) -> Result<(), gst::ErrorMessage> {
            self.state.lock().unwrap().flushing = false;
            Ok(())
        }

        fn fill(&self, offset: u64, length: u32, buffer: &mut gst::BufferRef) -> Result<gst::FlowSuccess, gst::FlowError> {
            let (cache, secs, sequential) = {
                let state = self.state.lock().unwrap();
                (state.cache.clone().ok_or(gst::FlowError::Error)?, state.secs, state.last_end == offset && offset > 0)
            };
            if offset >= cache.size {
                return Err(gst::FlowError::Eos);
            }
            let want = (length as u64).min(cache.size - offset);
            let rate = if secs > 0.0 { cache.size as f64 / secs } else { 16_000.0 };
            let resume = if sequential { ((rate * RESUME_SECS) as u64).max(want).min(cache.size - offset) } else { want };
            let started = Instant::now();
            let mut stalled = false;
            loop {
                let available = cache.available_from(offset);
                if available >= if stalled { resume } else { want } {
                    break;
                }
                if cache.has_failed() {
                    if available >= want {
                        break;
                    }
                    return Err(gst::FlowError::Error);
                }
                cache.ensure(offset);
                if !stalled && started.elapsed() >= STALL {
                    stalled = true;
                    self.buffering(0);
                }
                let state = self.state.lock().unwrap();
                if state.flushing || state.abandoned {
                    return Err(gst::FlowError::Flushing);
                }
                let _ = self.wake.wait_timeout(state, Duration::from_millis(30)).unwrap();
            }
            if stalled {
                self.buffering(100);
            }
            let bytes = cache.read_at(offset, want as usize).map_err(|_| gst::FlowError::Error)?;
            self.state.lock().unwrap().last_end = offset + want;
            buffer.set_size(bytes.len());
            buffer.copy_from_slice(0, &bytes).map_err(|_| gst::FlowError::Error)?;
            Ok(gst::FlowSuccess::Ok)
        }
    }

    impl CacheSrc {
        fn buffering(&self, percent: i32) {
            let obj = self.obj();
            let _ = obj.post_message(gst::message::Buffering::builder(percent).src(&*obj).build());
        }

        pub fn abandon(&self) {
            self.state.lock().unwrap().abandoned = true;
            self.wake.notify_all();
        }

        pub fn set_cache(&self, cache: Arc<TrackCache>, secs: f64) {
            let mut state = self.state.lock().unwrap();
            state.cache = Some(cache);
            state.secs = secs;
        }
    }

    impl URIHandlerImpl for CacheSrc {
        const URI_TYPE: gst::URIType = gst::URIType::Src;

        fn protocols() -> &'static [&'static str] {
            &[PROTOCOL]
        }

        fn uri(&self) -> Option<String> {
            self.state.lock().unwrap().uri.clone()
        }

        fn set_uri(&self, uri: &str) -> Result<(), glib::Error> {
            self.state.lock().unwrap().uri = Some(uri.to_string());
            Ok(())
        }
    }
}

glib::wrapper! {
    pub struct CacheSrc(ObjectSubclass<imp::CacheSrc>) @extends gst_base::BaseSrc, gst::Element, gst::Object, @implements gst::URIHandler;
}

impl CacheSrc {
    pub fn set_cache(&self, cache: Arc<TrackCache>, secs: f64) {
        self.imp().set_cache(cache, secs);
    }

    /// While finding a track's type, GStreamer stops the waiting reader before it unlocks the source.
    /// Shutting down during a stalled download hangs without this.
    pub fn abandon(&self) {
        self.imp().abandon();
    }
}

pub fn register() {
    if let Err(e) = gst::Element::register(None, "stillcachesrc", gst::Rank::PRIMARY, CacheSrc::static_type()) {
        eprintln!("[player] couldn't register the track cache source: {e}");
    }
}
