use std::cell::RefCell;
use std::pin::pin;
use std::rc::Rc;
use std::time::Duration;

use futures_util::future::{select, Either};
use mpris_server::zbus::fdo;
use mpris_server::{
    LocalPlayerInterface, LocalRootInterface, LocalServer, LoopStatus, Metadata, PlaybackRate, PlaybackStatus, Property,
    Time, TrackId, Volume,
};
use still_rest::ArtSize;

use crate::engine::Engine;
use crate::protocol::Event;

pub struct Hooks {
    pub raise: Box<dyn Fn()>,
    pub stop: Box<dyn Fn()>,
    pub quit: Box<dyn Fn()>,
}

struct StillMpris {
    player: Rc<Engine>,
    hooks: Hooks,
    server: Rc<RefCell<Option<Rc<LocalServer<StillMpris>>>>>,
}

fn status(player: &Engine) -> PlaybackStatus {
    match (player.track().is_some(), player.is_playing()) {
        (false, _) => PlaybackStatus::Stopped,
        (true, true) => PlaybackStatus::Playing,
        (true, false) => PlaybackStatus::Paused,
    }
}

fn metadata(player: &Engine) -> Metadata {
    let mut metadata = Metadata::new();
    let Some(track) = player.track() else { return metadata };
    let (program, guide) = (&track.program, track.guide());
    let safe: String = guide.id.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    if let Ok(id) = TrackId::try_from(format!("/net/dunevent/Still/track/{safe}")) {
        metadata.set_trackid(Some(id));
    }
    metadata.set_title(Some(guide.title.clone()));
    metadata.set_album(Some(program.title.clone()));
    if let Some(n) = &program.narrator {
        metadata.set_artist(Some([n.clone()]));
    }
    if let Some(d) = guide.duration {
        metadata.set_length(Some(Time::from_micros(d.as_micros() as i64)));
    }
    metadata.set_art_url(Some(program.art.as_ref().map(|a| a.url(ArtSize::Player)).unwrap_or_default()));
    metadata
}

impl StillMpris {
    async fn emit_seeked(&self) {
        let Some(server) = self.server.borrow().clone() else { return };
        let position = self.player.position().map(|p| Time::from_micros(p.as_micros() as i64)).unwrap_or(Time::ZERO);
        if let Err(e) = server.emit(mpris_server::Signal::Seeked { position }).await {
            eprintln!("[mpris] Seeked failed: {e}");
        }
    }
}

impl LocalRootInterface for StillMpris {
    async fn raise(&self) -> fdo::Result<()> {
        (self.hooks.raise)();
        Ok(())
    }

    async fn quit(&self) -> fdo::Result<()> {
        (self.hooks.quit)();
        Ok(())
    }

    async fn can_quit(&self) -> fdo::Result<bool> {
        Ok(true)
    }

    async fn fullscreen(&self) -> fdo::Result<bool> {
        Ok(false)
    }

    async fn set_fullscreen(&self, _value: bool) -> mpris_server::zbus::Result<()> {
        Ok(())
    }

    async fn can_set_fullscreen(&self) -> fdo::Result<bool> {
        Ok(false)
    }

    async fn can_raise(&self) -> fdo::Result<bool> {
        Ok(true)
    }

    async fn has_track_list(&self) -> fdo::Result<bool> {
        Ok(false)
    }

    async fn identity(&self) -> fdo::Result<String> {
        Ok("Still".to_string())
    }

    async fn desktop_entry(&self) -> fdo::Result<String> {
        Ok("net.dunevent.Still".to_string())
    }

    async fn supported_uri_schemes(&self) -> fdo::Result<Vec<String>> {
        Ok(vec![])
    }

    async fn supported_mime_types(&self) -> fdo::Result<Vec<String>> {
        Ok(vec![])
    }
}

impl LocalPlayerInterface for StillMpris {
    async fn next(&self) -> fdo::Result<()> {
        self.player.next();
        Ok(())
    }

    async fn previous(&self) -> fdo::Result<()> {
        self.player.previous();
        Ok(())
    }

    async fn pause(&self) -> fdo::Result<()> {
        self.player.set_playing(false);
        Ok(())
    }

    async fn play_pause(&self) -> fdo::Result<()> {
        self.player.toggle();
        Ok(())
    }

    async fn stop(&self) -> fdo::Result<()> {
        (self.hooks.stop)();
        Ok(())
    }

    async fn play(&self) -> fdo::Result<()> {
        self.player.set_playing(true);
        Ok(())
    }

    async fn seek(&self, offset: Time) -> fdo::Result<()> {
        let current = self.player.position().map(|p| p.as_secs_f64()).unwrap_or(0.0);
        self.player.seek(current + offset.as_micros() as f64 / 1e6);
        self.emit_seeked().await;
        Ok(())
    }

    async fn set_position(&self, _track_id: TrackId, position: Time) -> fdo::Result<()> {
        self.player.seek(position.as_micros() as f64 / 1e6);
        self.emit_seeked().await;
        Ok(())
    }

    async fn open_uri(&self, _uri: String) -> fdo::Result<()> {
        Ok(())
    }

    async fn playback_status(&self) -> fdo::Result<PlaybackStatus> {
        Ok(status(&self.player))
    }

    async fn loop_status(&self) -> fdo::Result<LoopStatus> {
        Ok(if self.player.state().loop_on { LoopStatus::Playlist } else { LoopStatus::None })
    }

    async fn set_loop_status(&self, loop_status: LoopStatus) -> mpris_server::zbus::Result<()> {
        self.player.set_loop(loop_status != LoopStatus::None);
        Ok(())
    }

    async fn rate(&self) -> fdo::Result<PlaybackRate> {
        Ok(1.0)
    }

    async fn set_rate(&self, _rate: PlaybackRate) -> mpris_server::zbus::Result<()> {
        Ok(())
    }

    async fn shuffle(&self) -> fdo::Result<bool> {
        Ok(false)
    }

    async fn set_shuffle(&self, _shuffle: bool) -> mpris_server::zbus::Result<()> {
        Ok(())
    }

    async fn metadata(&self) -> fdo::Result<Metadata> {
        Ok(metadata(&self.player))
    }

    async fn volume(&self) -> fdo::Result<Volume> {
        Ok(self.player.volume())
    }

    async fn set_volume(&self, volume: Volume) -> mpris_server::zbus::Result<()> {
        self.player.set_volume(volume);
        Ok(())
    }

    async fn position(&self) -> fdo::Result<Time> {
        Ok(self.player.position().map(|p| Time::from_micros(p.as_micros() as i64)).unwrap_or(Time::ZERO))
    }

    async fn minimum_rate(&self) -> fdo::Result<PlaybackRate> {
        Ok(1.0)
    }

    async fn maximum_rate(&self) -> fdo::Result<PlaybackRate> {
        Ok(1.0)
    }

    async fn can_go_next(&self) -> fdo::Result<bool> {
        Ok(self.player.state().can_go_next)
    }

    async fn can_go_previous(&self) -> fdo::Result<bool> {
        Ok(self.player.track().is_some())
    }

    async fn can_play(&self) -> fdo::Result<bool> {
        Ok(self.player.track().is_some())
    }

    async fn can_pause(&self) -> fdo::Result<bool> {
        Ok(self.player.track().is_some())
    }

    async fn can_seek(&self) -> fdo::Result<bool> {
        Ok(self.player.track().is_some())
    }

    async fn can_control(&self) -> fdo::Result<bool> {
        Ok(true)
    }
}

pub fn start(name: &'static str, player: &Rc<Engine>, hooks: Hooks) {
    let player = player.clone();
    glib::spawn_future_local(async move {
        let cell: Rc<RefCell<Option<Rc<LocalServer<StillMpris>>>>> = Rc::new(RefCell::new(None));
        let mpris = StillMpris { player: player.clone(), hooks, server: cell.clone() };
        // Registration has no time limit and can stall.
        let registration = pin!(LocalServer::new(name, mpris));
        let timeout = pin!(glib::timeout_future(Duration::from_secs(5)));
        let server = match select(registration, timeout).await {
            Either::Left((Ok(server), _)) => Rc::new(server),
            Either::Left((Err(e), _)) => {
                eprintln!("[mpris] not available: {e}");
                return;
            }
            Either::Right(_) => {
                eprintln!("[mpris] registration timed out");
                return;
            }
        };
        *cell.borrow_mut() = Some(server.clone());

        let last: Rc<RefCell<Option<(PlaybackStatus, Option<String>, bool, bool)>>> = Rc::default();
        let sync = {
            let (server, player) = (server.clone(), player.clone());
            move || {
                let (server, player, last) = (server.clone(), player.clone(), last.clone());
                glib::spawn_future_local(async move {
                    let state = player.state();
                    let id = player.track().map(|t| t.guide().id.clone());
                    let now = (status(&player), id, state.loop_on, state.can_go_next);
                    let previous = last.borrow().clone();
                    if previous.as_ref() == Some(&now) {
                        return;
                    }
                    *last.borrow_mut() = Some(now.clone());
                    let loaded = now.1.is_some();
                    let props = vec![
                        Property::PlaybackStatus(now.0),
                        Property::Metadata(metadata(&player)),
                        Property::LoopStatus(if now.2 { LoopStatus::Playlist } else { LoopStatus::None }),
                        Property::CanGoNext(now.3),
                        Property::CanGoPrevious(loaded),
                        Property::CanPlay(loaded),
                        Property::CanPause(loaded),
                        Property::CanSeek(loaded),
                    ];
                    if let Err(e) = server.properties_changed(props).await {
                        eprintln!("[mpris] update failed: {e}");
                    }
                });
            }
        };
        sync();
        player.connect(move |event| {
            if matches!(event, Event::Track(_) | Event::State(_)) {
                sync();
            }
        });
        server.run().await;
    });
}
