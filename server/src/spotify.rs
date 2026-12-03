//! Spotify Connect pro Raum: Jeder Raum erscheint in der Spotify-App als eigener Lautsprecher (librespot als
//! Bibliothek, braucht Spotify Premium). Die Musik geht nicht auf eine Soundkarte, sondern über den Mischer des
//! Raums zum Board (16 kHz mono, wie Stellas Stimme). Während eines Gesprächs wird sie leiser.
//!
//! Anmeldung: einmal für den ganzen Server über die Website (OAuth mit PKCE und der Client-ID von librespot).
//! Spotify leitet danach auf `http://127.0.0.1:5588/login?code=…` weiter. Die Seite lädt dort nicht, das ist
//! gewollt: Die Adresse aus der Adresszeile kommt in das Feld auf der Website. Der Server tauscht den Code gegen
//! ein Token, meldet sich damit einmal an und speichert die wiederverwendbaren Zugangsdaten in
//! `<daten>/spotify/credentials.json`. Alle Räume melden sich damit an.
//!
//! Steuerung: IDA schickt im Gespräch `music`-Befehle (play, pause, next, volume, load …), die hier am
//! Spotify-Gerät des Raums landen. Dazu meldet der Raum beim Ticket seinen Namen in der Spotify-App.

use crate::dsp::Downsampler;
use crate::room::{Hub, Room};
use base64::Engine;
use librespot_connect::{ConnectConfig, LoadRequest, LoadRequestOptions, Spirc};
use librespot_core::authentication::Credentials;
use librespot_core::cache::Cache;
use librespot_core::config::SessionConfig;
use librespot_core::session::Session;
use librespot_playback::audio_backend::{Sink, SinkResult};
use librespot_playback::config::{Bitrate, PlayerConfig};
use librespot_playback::convert::Converter;
use librespot_playback::decoder::AudioPacket;
use librespot_playback::mixer::softmixer::SoftMixer;
use librespot_playback::mixer::{Mixer, MixerConfig};
use librespot_playback::player::{Player, PlayerEvent};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};

/// Für diese Weiterleitung ist die Client-ID von librespot bei Spotify eingetragen.
const REDIRECT: &str = "http://127.0.0.1:5588/login";
const SCOPES: &str = "streaming user-read-private user-read-playback-state user-modify-playback-state user-read-currently-playing app-remote-control";
/// Spotify liefert 44,1 kHz Stereo.
const SPOTIFY_RATE: u32 = 44_100;
/// So viel Musik darf höchstens vorrätig sein, sonst wartet der Spieler (Samples, 16 kHz → 0,4 s).
const MUSIC_AHEAD: usize = 6400;
/// So lange gilt ein angefangener Anmelde-Link.
const LOGIN_VALID: Duration = Duration::from_secs(15 * 60);

/// Zustand des Spotify-Geräts eines Raums (für Website und Ticket).
#[derive(Debug, Clone, Serialize, Default)]
pub struct Status {
    /// Mit Spotify verbunden, in der App sichtbar.
    pub running: bool,
    /// Name in der Spotify-App.
    pub name: String,
    pub playing: bool,
    pub track: String,
    pub error: String,
}

/// Befehle an das Spotify-Gerät eines Raums (von IDA oder der Website).
#[derive(Debug, Clone, PartialEq)]
pub enum Ctrl {
    Play,
    Pause,
    Toggle,
    Next,
    Prev,
    /// Lautstärke in Prozent.
    Volume(u32),
    /// Lauter (+) oder leiser (−) in Prozentpunkten.
    VolumeBy(i32),
    /// Spotify-URI abspielen (Lied, Album, Playlist, Künstler).
    Load(String),
}

impl Ctrl {
    pub fn parse(action: &str, value: Option<i64>, uri: &str) -> Option<Self> {
        Some(match action {
            "play" | "resume" => Ctrl::Play,
            "pause" | "stop" => Ctrl::Pause,
            "toggle" => Ctrl::Toggle,
            "next" => Ctrl::Next,
            "prev" | "previous" => Ctrl::Prev,
            "volume" => Ctrl::Volume(value?.clamp(0, 100) as u32),
            "louder" => Ctrl::VolumeBy(value.unwrap_or(10).clamp(1, 100) as i32),
            "quieter" => Ctrl::VolumeBy(-(value.unwrap_or(10).clamp(1, 100) as i32)),
            "load" if uri.starts_with("spotify:") => Ctrl::Load(uri.to_string()),
            _ => return None,
        })
    }
}

struct Pending {
    verifier: String,
    state: String,
    at: Instant,
}

/// Das Spotify-Konto des Servers (eins für alle Räume).
pub struct Account {
    dir: PathBuf,
    pending: Mutex<Option<Pending>>,
    /// Steigt bei An- und Abmeldung: die Räume verbinden sich dann neu.
    pub generation: watch::Sender<u64>,
}

impl Account {
    pub fn new(data: &std::path::Path) -> Self {
        Self {
            dir: data.join("spotify"),
            pending: Mutex::new(None),
            generation: watch::channel(0).0,
        }
    }

    fn cache(&self) -> Option<Cache> {
        Cache::new(Some(self.dir.clone()), None, None, None)
            .map_err(|e| tracing::warn!("Spotify: Zugangsdaten-Ordner geht nicht ({e})"))
            .ok()
    }

    pub fn credentials(&self) -> Option<Credentials> {
        self.cache()?.credentials()
    }

    /// Angemeldeter Spotify-Nutzer (leer = nicht angemeldet).
    pub fn user(&self) -> Option<String> {
        self.credentials()
            .map(|c| c.username.unwrap_or_else(|| "angemeldet".into()))
    }

    /// Neuer Anmelde-Link (PKCE); der vorige verfällt.
    pub fn login_url(&self) -> String {
        let verifier = random_token(64);
        let state = random_token(16);
        let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(Sha256::digest(verifier.as_bytes()));
        let url = format!(
            "https://accounts.spotify.com/authorize?response_type=code&client_id={}&redirect_uri={}&scope={}&state={state}&code_challenge_method=S256&code_challenge={challenge}",
            SessionConfig::default().client_id,
            encode(REDIRECT),
            encode(SCOPES),
        );
        *self.pending.lock().unwrap() = Some(Pending {
            verifier,
            state,
            at: Instant::now(),
        });
        url
    }

    /// Weiterleitungs-Adresse (oder nur den Code) einlösen, einmal anmelden und die Zugangsdaten speichern.
    pub async fn finish(&self, pasted: &str) -> anyhow::Result<String> {
        let (code, state) = code_from(pasted)
            .ok_or_else(|| anyhow::anyhow!("In der Adresse steht kein Code (…/login?code=…)"))?;
        let verifier = {
            let p = self.pending.lock().unwrap();
            let Some(p) = p.as_ref().filter(|p| p.at.elapsed() < LOGIN_VALID) else {
                anyhow::bail!("Anmeldung abgelaufen – bitte noch einmal „Bei Spotify anmelden“");
            };
            if state.as_deref().is_some_and(|s| s != p.state) {
                anyhow::bail!(
                    "Die Adresse gehört zu einem älteren Anmelde-Link – bitte den neuesten nehmen"
                );
            }
            p.verifier.clone()
        };
        let res = reqwest::Client::new()
            .post("https://accounts.spotify.com/api/token")
            .form(&[
                ("grant_type", "authorization_code"),
                ("code", code.as_str()),
                ("redirect_uri", REDIRECT),
                ("client_id", SessionConfig::default().client_id.as_str()),
                ("code_verifier", verifier.as_str()),
            ])
            .timeout(Duration::from_secs(15))
            .send()
            .await?;
        let status = res.status();
        let body: serde_json::Value = res.json().await.unwrap_or_default();
        let Some(token) = body["access_token"]
            .as_str()
            .filter(|_| status.is_success())
        else {
            let why = body["error_description"]
                .as_str()
                .or(body["error"].as_str())
                .unwrap_or("unbekannt");
            anyhow::bail!(
                "Spotify lehnt den Code ab ({why}) – Code schon benutzt? Dann neu anmelden"
            );
        };
        std::fs::create_dir_all(&self.dir)?;
        let session = Session::new(SessionConfig::default(), self.cache());
        let connected = tokio::time::timeout(
            Duration::from_secs(20),
            session.connect(Credentials::with_access_token(token), true),
        )
        .await;
        let user = session.username();
        session.shutdown();
        match connected {
            Err(_) => anyhow::bail!("Spotify antwortet nicht"),
            Ok(Err(e)) => anyhow::bail!("Anmeldung bei Spotify fehlgeschlagen: {e}"),
            Ok(Ok(())) => {}
        }
        *self.pending.lock().unwrap() = None;
        self.generation.send_modify(|g| *g += 1);
        Ok(user)
    }

    pub fn logout(&self) {
        let _ = std::fs::remove_file(self.dir.join("credentials.json"));
        self.generation.send_modify(|g| *g += 1);
    }
}

fn random_token(len: usize) -> String {
    use rand::Rng;
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~";
    let mut rng = rand::rng();
    (0..len)
        .map(|_| CHARS[rng.random_range(0..CHARS.len())] as char)
        .collect()
}

/// Prozent-Kodierung für Adress-Parameter.
fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Code (und state) aus der eingefügten Adresse; ein nackter Code geht auch.
fn code_from(pasted: &str) -> Option<(String, Option<String>)> {
    let p = pasted.trim();
    let Some(query) = p.split_once('?').map(|(_, q)| q) else {
        let ok = p.len() > 20
            && p.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.~".contains(&b));
        return ok.then(|| (p.to_string(), None));
    };
    let get = |k: &str| {
        query
            .split(['&', '#'])
            .find_map(|kv| kv.strip_prefix(k)?.strip_prefix('='))
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    };
    Some((get("code")?, get("state")))
}

/// Feste Geräte-Kennung pro Raum, damit die Spotify-App ihn nach einem Neustart wiedererkennt.
fn device_id(room_id: &str) -> String {
    Sha256::digest(format!("ida-server:{room_id}").as_bytes())
        .iter()
        .take(20)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Name in der Spotify-App: der Raumname.
pub fn device_name(room: &Room) -> String {
    let n = room.name();
    let n = n.trim();
    if n.is_empty() {
        "IDA Lautsprecher".into()
    } else {
        n.to_string()
    }
}

fn set(room: &Room, f: impl FnOnce(&mut Status)) {
    f(&mut room.spotify.lock().unwrap());
}

/// Spotify-Gerät eines Raums: verbindet sich, sobald der Server angemeldet ist, und hält die Verbindung.
pub async fn run(hub: Arc<Hub>, room: Arc<Room>) {
    let mut gen_rx = hub.spotify.generation.subscribe();
    let mut fails = 0u32;
    while !room.removed.load(Ordering::Relaxed) {
        gen_rx.borrow_and_update();
        let Some(creds) = hub.spotify.credentials() else {
            set(&room, |s| *s = Status::default());
            wait(&mut gen_rx, Duration::from_secs(5)).await;
            continue;
        };
        match session(&hub, &room, creds, &mut gen_rx).await {
            Ok(()) => fails = 0,
            Err(e) => {
                fails += 1;
                room.log(format!("Spotify: {e:#}"));
                set(&room, |s| s.error = format!("{e:#}"));
                let pause = Duration::from_secs((5u64 << fails.min(6)).min(300));
                wait(&mut gen_rx, pause).await;
            }
        }
    }
}

/// Wartet, bis sich die Anmeldung ändert oder die Zeit um ist.
async fn wait(gen_rx: &mut watch::Receiver<u64>, d: Duration) {
    let _ = tokio::time::timeout(d, gen_rx.changed()).await;
}

/// Eine Verbindung: Ende mit `Ok` = gewollt neu verbinden (Name geändert, neu angemeldet, Raum gelöscht).
async fn session(
    hub: &Hub,
    room: &Arc<Room>,
    creds: Credentials,
    gen_rx: &mut watch::Receiver<u64>,
) -> anyhow::Result<()> {
    let name = device_name(room);
    let cfg = SessionConfig {
        device_id: device_id(&room.id()),
        ..SessionConfig::default()
    };
    let session = Session::new(cfg, hub.spotify.cache());
    let mixer: Arc<dyn Mixer> = Arc::new(SoftMixer::open(MixerConfig::default())?);
    // Zum Board geht ohnehin nur 16 kHz: die kleinste Qualität spart Daten und klingt gleich
    let player_cfg = PlayerConfig {
        bitrate: Bitrate::Bitrate96,
        ..PlayerConfig::default()
    };
    let sink_room = room.clone();
    let player = Player::new(
        player_cfg,
        session.clone(),
        mixer.get_soft_volume(),
        move || Box::new(RoomSink::new(sink_room)) as Box<dyn Sink>,
    );
    let mut events = player.get_player_event_channel();
    let connect_cfg = ConnectConfig {
        name: name.clone(),
        ..ConnectConfig::default()
    };
    let (spirc, task) = tokio::time::timeout(
        Duration::from_secs(30),
        Spirc::new(connect_cfg, session.clone(), creds, player, mixer.clone()),
    )
    .await
    .map_err(|_| anyhow::anyhow!("Spotify antwortet nicht"))??;
    let mut task = Box::pin(task);
    let (tx, mut rx) = mpsc::unbounded_channel();
    *room.spotify_tx.lock().unwrap() = Some(tx);
    set(room, |s| {
        *s = Status {
            running: true,
            name: name.clone(),
            ..Status::default()
        }
    });
    room.log(format!("Spotify: in der App als „{name}“"));
    let mut check = tokio::time::interval(Duration::from_secs(2));
    let mut task_done = false;
    let result = loop {
        tokio::select! {
            _ = &mut task => {
                task_done = true;
                break Err(anyhow::anyhow!("Verbindung zu Spotify getrennt"));
            }
            Some(ev) = events.recv() => on_event(room, ev),
            Some(c) = rx.recv() => {
                if let Err(e) = apply(&spirc, mixer.as_ref(), c.clone()) {
                    room.log(format!("Spotify: {c:?} ging nicht ({e})"));
                }
            }
            _ = gen_rx.changed() => break Ok(()),
            _ = check.tick() => {
                if room.removed.load(Ordering::Relaxed) || device_name(room) != name {
                    break Ok(());
                }
            }
        }
    };
    *room.spotify_tx.lock().unwrap() = None;
    let _ = spirc.shutdown();
    if !task_done {
        let _ = tokio::time::timeout(Duration::from_secs(3), &mut task).await;
    }
    session.shutdown();
    set(room, |s| {
        s.running = false;
        s.playing = false;
    });
    result
}

fn on_event(room: &Room, ev: PlayerEvent) {
    match ev {
        PlayerEvent::Playing { .. } => set(room, |s| s.playing = true),
        PlayerEvent::Paused { .. } | PlayerEvent::Stopped { .. } => {
            set(room, |s| s.playing = false)
        }
        PlayerEvent::TrackChanged { audio_item } => {
            let name = audio_item.name.clone();
            set(room, |s| s.track = name);
        }
        _ => {}
    }
}

fn percent_to_volume(p: i64) -> u16 {
    (p.clamp(0, 100) * u16::MAX as i64 / 100) as u16
}

fn apply(spirc: &Spirc, mixer: &dyn Mixer, c: Ctrl) -> Result<(), librespot_core::Error> {
    match c {
        // Läuft die Musik gerade woanders (Handy, PC), holt `transfer` sie hierher; sonst einfach weiter
        Ctrl::Play => {
            spirc.transfer(None)?;
            spirc.play()
        }
        Ctrl::Pause => spirc.pause(),
        Ctrl::Toggle => spirc.play_pause(),
        Ctrl::Next => spirc.next(),
        Ctrl::Prev => spirc.prev(),
        Ctrl::Volume(p) => spirc.set_volume(percent_to_volume(p as i64)),
        Ctrl::VolumeBy(d) => {
            let now = (mixer.volume() as i64 * 100 + u16::MAX as i64 / 2) / u16::MAX as i64;
            spirc.set_volume(percent_to_volume(now + d as i64))
        }
        Ctrl::Load(uri) => {
            spirc.activate()?;
            let opts = LoadRequestOptions {
                start_playing: true,
                ..LoadRequestOptions::default()
            };
            let single = uri.starts_with("spotify:track:") || uri.starts_with("spotify:episode:");
            spirc.load(if single {
                LoadRequest::from_tracks(vec![uri], opts)
            } else {
                LoadRequest::from_context_uri(uri, opts)
            })
        }
    }
}

/// Ausgabe des Spotify-Spielers: Stereo 44,1 kHz → mono 16 kHz in die Musik-Warteschlange des Raums.
/// Läuft im Thread des Spielers; wartet, solange genug vorrätig ist (so bestimmt der Mischer das Tempo).
struct RoomSink {
    room: Arc<Room>,
    down: Downsampler,
    mono: Vec<i16>,
    out: Vec<i16>,
}

impl RoomSink {
    fn new(room: Arc<Room>) -> Self {
        Self {
            room,
            down: Downsampler::new(SPOTIFY_RATE, crate::room::RATE),
            mono: Vec::new(),
            out: Vec::new(),
        }
    }
}

impl Sink for RoomSink {
    fn start(&mut self) -> SinkResult<()> {
        self.down.reset();
        Ok(())
    }

    fn write(&mut self, packet: AudioPacket, _: &mut Converter) -> SinkResult<()> {
        let AudioPacket::Samples(s) = packet else {
            return Ok(());
        };
        self.mono.clear();
        self.mono.extend(
            s.as_chunks::<2>()
                .0
                .iter()
                .map(|c| (((c[0] + c[1]) * 0.5).clamp(-1.0, 1.0) * 32767.0) as i16),
        );
        self.out.clear();
        self.down.process(&self.mono, &mut self.out);
        while self.room.music_len() > MUSIC_AHEAD && !self.room.removed.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(10));
        }
        self.room.push_music(&self.out);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn befehle_von_ida() {
        assert_eq!(Ctrl::parse("pause", None, ""), Some(Ctrl::Pause));
        assert_eq!(
            Ctrl::parse("volume", Some(140), ""),
            Some(Ctrl::Volume(100))
        );
        assert_eq!(Ctrl::parse("volume", None, ""), None);
        assert_eq!(Ctrl::parse("quieter", None, ""), Some(Ctrl::VolumeBy(-10)));
        assert_eq!(
            Ctrl::parse("load", None, "spotify:track:abc"),
            Some(Ctrl::Load("spotify:track:abc".into()))
        );
        assert_eq!(Ctrl::parse("load", None, "https://evil"), None);
        assert_eq!(Ctrl::parse("tanzen", None, ""), None);
    }

    #[test]
    fn code_aus_der_adresse() {
        assert_eq!(
            code_from("http://127.0.0.1:5588/login?code=AQBxyz_123-abc&state=s1"),
            Some(("AQBxyz_123-abc".into(), Some("s1".into())))
        );
        assert_eq!(
            code_from(" AQDabcdefghijklmnopqrstuvwxyz0123 "),
            Some(("AQDabcdefghijklmnopqrstuvwxyz0123".into(), None))
        );
        assert_eq!(
            code_from("http://127.0.0.1:5588/login?error=access_denied"),
            None
        );
        assert_eq!(code_from("hallo"), None);
    }

    #[test]
    fn anmelde_link() {
        let a = Account::new(std::path::Path::new("/tmp/ida-spotify-test"));
        let url = a.login_url();
        assert!(url.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A5588%2Flogin"));
        assert!(url.contains("scope=streaming%20"));
        assert!(url.contains("code_challenge_method=S256"));
        assert!(a.pending.lock().unwrap().is_some());
    }

    #[test]
    fn feste_geraete_kennung() {
        assert_eq!(device_id("aa"), device_id("aa"));
        assert_ne!(device_id("aa"), device_id("bb"));
        assert_eq!(device_id("aa").len(), 40);
    }

    #[test]
    fn lautstaerke() {
        assert_eq!(percent_to_volume(100), u16::MAX);
        assert_eq!(percent_to_volume(-5), 0);
        assert_eq!(percent_to_volume(50), u16::MAX / 2);
    }
}
