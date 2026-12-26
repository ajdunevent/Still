use std::rc::Rc;

use serde::{Deserialize, Serialize};
use still_rest::{Guide, Program};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Command {
    Play { program: Rc<Program>, index: usize, through: bool, pack_id: Option<String> },
    /// Keeps the current track until the download opens. Answered with `Track` or `Unavailable`.
    Open { program: Rc<Program>, pack_id: Option<String> },
    CancelOpen,
    Toggle,
    SetPlaying(bool),
    Next,
    Previous,
    Skip(f64),
    Seek { secs: f64, serial: u64 },
    SetLoop(bool),
    SetVolume(f64),
    SetMuted(bool),
    SetScene(Option<String>),
    SetSleep(Option<Sleep>),
    Stop,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Event {
    Track(Option<Track>),
    State(State),
    Progress(Progress),
    /// Not sent for `SetVolume` or `SetMuted`, whose sender shows it.
    Volume { volume: f64, muted: bool },
    Unavailable(String),
    Sleep(Option<Sleep>),
    Quit,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Sleep {
    /// Seconds from now.
    In(f64),
    TrackEnd,
    ListEnd,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Track {
    pub program: Rc<Program>,
    pub index: usize,
    pub through: bool,
    pub pack_id: Option<String>,
}

impl Track {
    pub fn guide(&self) -> &Guide {
        &self.program.guides[self.index]
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct State {
    pub playing: bool,
    pub waiting: bool,
    pub loop_on: bool,
    pub can_go_next: bool,
    pub error: Option<String>,
}

impl Default for State {
    fn default() -> Self {
        Self { playing: false, waiting: false, loop_on: true, can_go_next: false, error: None }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Progress {
    pub position: f64,
    pub duration: f64,
    /// Seconds of the track.
    pub downloaded: Option<f64>,
    /// Of the last `Seek` taken into account.
    pub serial: u64,
}

/// The player's state, for the service that takes over.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Saved {
    pub track: Option<Track>,
    pub playing: bool,
    pub loop_on: bool,
    pub muted: bool,
    pub position: f64,
    pub duration: f64,
    /// Calm was told about this play.
    pub reported: bool,
    pub scene_id: Option<String>,
    pub sleep: Option<Sleep>,
}
