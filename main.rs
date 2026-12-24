#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use base64::{engine::general_purpose::STANDARD, Engine};
use dioxus::desktop::{Config, LogicalSize, WindowBuilder};
use dioxus::prelude::*;
use rodio::{Decoder, OutputStream, OutputStreamHandle, Sink};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufReader, Cursor};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use youtube::{PlayerServer, Playlist, Video};

mod youtube;

#[derive(Clone)]
struct Track {
    path: String,
    title: String,
    album: String,
}

struct Player {
    tracks: Vec<Track>,
    album: Option<String>,
    search: String,
    queue: Vec<usize>,
    current: Option<usize>,
    playing: bool,
    shuffle: bool,
    volume: f32,
    position: f64,
    duration: f64,
    message: String,
    covers: HashMap<String, String>,
    output: Option<(OutputStream, OutputStreamHandle)>,
    sink: Option<Sink>,
}

// Where the app keeps your folder and pictures
fn data_file(name: &str) -> PathBuf {
    let dir = dirs::data_local_dir().unwrap_or_default().join("CrimsonDeck");
    let _ = fs::create_dir_all(&dir);
    dir.join(name)
}

fn walk(dir: &Path, root: &Path, out: &mut Vec<Track>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_dir() {
            walk(&path, root, out);
        } else if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("mp3")) {
            let album = path
                .parent()
                .and_then(|p| p.strip_prefix(root).ok())
                .map(|p| p.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Loose tracks".into());
            out.push(Track {
                title: path.file_stem().unwrap_or_default().to_string_lossy().into_owned(),
                path: path.to_string_lossy().into_owned(),
                album,
            });
        }
    }
}

fn picture(path: &Path) -> Option<String> {
    let small = image::open(path).ok()?.thumbnail(500, 500).to_rgb8();
    let mut bytes = Vec::new();
    small
        .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Jpeg)
        .ok()?;
    Some(format!("data:image/jpeg;base64,{}", STANDARD.encode(bytes)))
}

fn clock(seconds: f64) -> String {
    let s = seconds as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

impl Player {
    fn new() -> Self {
        let covers = fs::read_to_string(data_file("covers.json"))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        let mut player = Player {
            tracks: Vec::new(),
            album: None,
            search: String::new(),
            queue: Vec::new(),
            current: None,
            playing: false,
            shuffle: false,
            volume: 0.7,
            position: 0.0,
            duration: 0.0,
            message: "Pick your music folder".into(),
            covers,
            output: OutputStream::try_default().ok(),
            sink: None,
        };
        if let Ok(folder) = fs::read_to_string(data_file("folder.txt")) {
            player.load(PathBuf::from(folder));
        }
        player
    }

    fn load(&mut self, folder: PathBuf) {
        let mut tracks = Vec::new();
        walk(&folder, &folder, &mut tracks);
        tracks.sort_by_key(|t| (t.album.to_lowercase(), t.title.to_lowercase()));
        let _ = fs::write(data_file("folder.txt"), folder.to_string_lossy().as_bytes());
        self.sink = None;
        self.current = None;
        self.playing = false;
        self.position = 0.0;
        self.duration = 0.0;
        self.album = None;
        self.queue = (0..tracks.len()).collect();
        self.message = format!("{} songs ready", tracks.len());
        self.tracks = tracks;
    }

    fn shown(&self) -> Vec<usize> {
        let search = self.search.to_lowercase();
        (0..self.tracks.len())
            .filter(|&i| {
                let t = &self.tracks[i];
                self.album.as_ref().is_none_or(|a| *a == t.album)
                    && t.title.to_lowercase().contains(&search)
            })
            .collect()
    }

    // Makes a fresh audio output for one song
    fn open(&self, path: &str) -> Option<Sink> {
        let (_, handle) = self.output.as_ref()?;
        let sink = Sink::try_new(handle).ok()?;
        let source = Decoder::new(BufReader::new(File::open(path).ok()?)).ok()?;
        sink.set_volume(self.volume);
        sink.append(source);
        Some(sink)
    }

    fn play(&mut self, index: usize) {
        let path = self.tracks[index].path.clone();
        self.sink = None;
        self.current = Some(index);
        self.position = 0.0;
        self.duration = mp3_duration::from_path(&path).unwrap_or_default().as_secs_f64();
        self.sink = self.open(&path);
        self.playing = self.sink.is_some();
        self.message = if self.playing {
            self.tracks[index].title.clone()
        } else {
            format!("Could not play: {}", self.tracks[index].title)
        };
    }

    fn toggle(&mut self) {
        if let Some(sink) = &self.sink {
            if self.playing {
                sink.pause();
            } else {
                sink.play();
            }
            self.playing = !self.playing;
        } else {
            let shown = self.shown();
            if let Some(&first) = shown.first() {
                self.queue = shown;
                self.play(first);
            }
        }
    }

    fn step(&mut self, direction: isize) {
        let length = self.queue.len();
        if length == 0 {
            return;
        }
        let here = self
            .current
            .and_then(|c| self.queue.iter().position(|&i| i == c));
        let next = match here {
            Some(here) if self.shuffle && length > 1 => {
                let random = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |d| d.subsec_nanos() as usize / 100);
                (here + 1 + random % (length - 1)) % length
            }
            Some(here) => (here as isize + direction).rem_euclid(length as isize) as usize,
            None => 0,
        };
        self.play(self.queue[next]);
    }

    fn seek(&mut self, seconds: f64) {
        let Some(current) = self.current else { return };
        // Reopen when going backwards, which is more reliable for MP3
        if seconds < self.position {
            let path = self.tracks[current].path.clone();
            self.sink = None;
            self.sink = self.open(&path);
            if !self.playing {
                if let Some(sink) = &self.sink {
                    sink.pause();
                }
            }
        }
        if let Some(sink) = &self.sink {
            if sink.try_seek(Duration::from_secs_f64(seconds.max(0.0))).is_ok() {
                self.position = seconds;
            }
        }
    }

    fn set_volume(&mut self, volume: f32) {
        self.volume = volume;
        if let Some(sink) = &self.sink {
            sink.set_volume(volume);
        }
    }

    fn set_cover(&mut self, path: String, data: Option<String>) {
        match data {
            Some(data) => self.covers.insert(path, data),
            None => self.covers.remove(&path),
        };
        if let Ok(text) = serde_json::to_string(&self.covers) {
            let _ = fs::write(data_file("covers.json"), text);
        }
    }

    fn tick(&mut self) {
        let Some(sink) = &self.sink else { return };
        if sink.empty() {
            self.step(1);
        } else {
            self.position = sink.get_pos().as_secs_f64();
        }
    }
}

fn pick_folder(mut player: Signal<Player>) {
    spawn(async move {
        if let Some(folder) = rfd::AsyncFileDialog::new().pick_folder().await {
            player.write().load(folder.path().to_path_buf());
        }
    });
}

fn pick_picture(mut player: Signal<Player>, song: String) {
    spawn(async move {
        let dialog = rfd::AsyncFileDialog::new()
            .add_filter("Pictures", &["png", "jpg", "jpeg", "webp", "gif", "bmp"]);
        if let Some(file) = dialog.pick_file().await {
            match picture(file.path()) {
                Some(data) => player.write().set_cover(song, Some(data)),
                None => player.write().message = "Could not open that picture".into(),
            }
        }
    });
}

static SERVER: OnceLock<Option<PlayerServer>> = OnceLock::new();

fn server() -> Option<&'static PlayerServer> {
    SERVER.get_or_init(PlayerServer::start).as_ref()
}

// Everything the YouTube tab remembers while the app is open
#[derive(Default)]
struct Tube {
    open: bool,
    signed_in: bool,
    busy: bool,
    message: String,
    playlists: Vec<Playlist>,
    selected: Option<String>,
    videos: Vec<Video>,
    current: Option<usize>,
}

// Runs slow internet work away from the screen
async fn background<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|e| Err(e.to_string()))
}

fn load_playlists(mut tube: Signal<Tube>) {
    {
        let mut t = tube.write();
        t.busy = true;
        t.message = "Loading your playlists...".into();
    }
    spawn(async move {
        let result = background(youtube::playlists).await;
        let mut t = tube.write();
        t.busy = false;
        t.signed_in = youtube::signed_in();
        match result {
            Ok(playlists) => {
                t.playlists = playlists;
                t.message = "Pick a playlist".into();
            }
            Err(message) => t.message = message,
        }
    });
}

fn load_videos(mut tube: Signal<Tube>, playlist: String) {
    {
        let mut t = tube.write();
        t.selected = Some(playlist.clone());
        t.videos.clear();
        t.current = None;
        t.message = "Loading...".into();
    }
    spawn(async move {
        let id = playlist.clone();
        let result = background(move || youtube::videos(&id)).await;
        let mut t = tube.write();
        // Ignore the answer if another playlist was picked meanwhile
        if t.selected.as_ref() != Some(&playlist) {
            return;
        }
        t.signed_in = youtube::signed_in();
        match result {
            Ok(videos) => {
                t.message = format!("{} videos", videos.len());
                t.videos = videos;
            }
            Err(message) => t.message = message,
        }
    });
}

fn connect(mut tube: Signal<Tube>) {
    if tube.peek().busy {
        return;
    }
    spawn(async move {
        if !youtube::has_client() {
            let dialog = rfd::AsyncFileDialog::new()
                .set_title("Pick your Google client file")
                .add_filter("Google client file", &["json"]);
            let Some(file) = dialog.pick_file().await else {
                return;
            };
            if let Err(message) = youtube::save_client(file.path()) {
                tube.write().message = message;
                return;
            }
        }
        {
            let mut t = tube.write();
            t.busy = true;
            t.message = "Finish signing in in your browser...".into();
        }
        match background(youtube::sign_in).await {
            Ok(()) => load_playlists(tube),
            Err(message) => {
                // Ask for the file again next time, in case it was the wrong one
                youtube::forget_client();
                let mut t = tube.write();
                t.busy = false;
                t.message = message;
            }
        }
    });
}

fn sign_out(mut tube: Signal<Tube>) {
    spawn(async move {
        let _ = background(|| {
            youtube::sign_out();
            Ok(())
        })
        .await;
        tube.set(Tube {
            open: true,
            message: "Signed out".into(),
            ..Tube::default()
        });
    });
}

fn toggle_youtube(mut tube: Signal<Tube>) {
    let open = !tube.peek().open;
    let load = {
        let mut t = tube.write();
        t.open = open;
        t.current = None; // a video never plays while hidden
        open && t.signed_in && !t.busy && t.playlists.is_empty()
    };
    if load {
        load_playlists(tube);
    }
}

// Only one thing plays at a time, so the MP3 pauses first
fn watch(mut player: Signal<Player>, mut tube: Signal<Tube>, index: usize) {
    if player.peek().playing {
        player.write().toggle();
    }
    tube.write().current = Some(index);
}

fn video_step(player: Signal<Player>, tube: Signal<Tube>, direction: isize) {
    let (length, current) = {
        let t = tube.peek();
        (t.videos.len() as isize, t.current)
    };
    if length > 0 {
        let next = current.map_or(0, |i| (i as isize + direction).rem_euclid(length) as usize);
        watch(player, tube, next);
    }
}

const CSS: &str = r#"
:root{--red:#e5001f;--ink:#0b0708}
*{box-sizing:border-box;margin:0;padding:0}
body{height:100vh;overflow:hidden;background:var(--ink);color:#fff;font:15px "Segoe UI",sans-serif;user-select:none}
.bg{position:fixed;inset:0;overflow:hidden;background:repeating-conic-gradient(from 0deg at 18% 62%,#e5001f 0 9deg,#8d0013 9deg 18deg)}
.bg i{position:absolute;display:block}
.bg i:nth-child(1){left:38%;top:-30%;width:80%;height:170%;background:var(--ink);transform:rotate(16deg)}
.bg i:nth-child(2){left:35%;top:-30%;width:2%;height:170%;background:#fff;transform:rotate(16deg)}
.bg i:nth-child(3){right:-10%;bottom:-25%;width:55%;height:55%;background:var(--red);transform:rotate(-14deg);animation:drift 9s ease-in-out infinite alternate}
.bg i:nth-child(4){left:-10%;top:-8%;width:55%;height:18%;background:#fff;transform:rotate(-7deg);opacity:.9}
.bg:after{content:"";position:absolute;inset:0;background:radial-gradient(#000 30%,transparent 32%) 0 0/10px 10px;opacity:.3}
@keyframes drift{to{translate:-70px -20px}}
@keyframes slam{from{opacity:0;translate:80px 0}}
.glass{background:linear-gradient(135deg,rgba(255,255,255,.16),rgba(12,3,5,.5));backdrop-filter:blur(30px) saturate(170%);border:1px solid rgba(255,255,255,.25);box-shadow:0 20px 50px rgba(0,0,0,.55),inset 0 1px 0 rgba(255,255,255,.25)}
main{position:relative;height:100vh;padding:20px 26px;display:grid;gap:14px 30px;grid-template:auto auto minmax(0,1fr)/340px minmax(0,1fr)}
header{grid-column:1/-1;display:flex;gap:18px;align-items:center}
h1{font:italic 900 34px "Arial Black",Impact,sans-serif;background:var(--ink);padding:2px 24px;transform:rotate(-5deg) skew(-10deg);box-shadow:9px 7px 0 var(--red);white-space:nowrap}
input[type=search]{margin-left:auto;width:300px;padding:11px 16px;color:#fff;outline:none;font:inherit}
button{font:italic 900 14px "Arial Black",sans-serif;color:#fff;cursor:pointer;border:0;padding:11px 16px;background:var(--ink);clip-path:polygon(8% 0,100% 8%,92% 100%,0 90%);transition:.12s}
button:hover,button.on{background:#fff;color:var(--red);scale:1.08}
#open,#play{background:var(--red)}#open:hover,#play:hover{background:#fff}
#albums{grid-column:1/-1;display:flex;gap:8px;overflow-x:auto;padding:6px 4px}
#albums div{flex:none;cursor:pointer;font:italic 900 20px "Arial Black",sans-serif;padding:4px 22px;background:var(--ink);transform:skew(-14deg)}
#albums div:nth-child(even){rotate:2deg}#albums div:nth-child(odd){rotate:-2deg}
#albums div:hover,#albums div.on{background:#fff;color:var(--ink);box-shadow:6px 5px 0 var(--red)}
footer{padding:20px;display:flex;flex-direction:column;justify-content:center;gap:14px;align-self:stretch;min-height:0;transform:rotate(-1.5deg)}
#cover{width:min(100%,32vh);aspect-ratio:1;align-self:center;display:grid;place-items:center;font-size:60px;cursor:pointer;background:rgba(0,0,0,.4) center/cover;border:5px solid #fff;box-shadow:12px 12px 0 var(--red);rotate:-3deg;flex:none}
#now{font:italic 900 22px "Arial Black",sans-serif;text-align:center;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.line{display:flex;align-items:center;gap:8px;justify-content:center}
input[type=range]{accent-color:var(--red);cursor:pointer;min-width:0}#seek{flex:1}
#list{overflow-y:auto;overflow-x:hidden;min-height:0;padding:6px 20px 20px 6px;counter-reset:n}
.row{counter-increment:n;display:flex;align-items:center;gap:14px;margin-bottom:10px;padding:10px 24px 10px 16px;cursor:pointer;background:rgba(10,2,4,.55);backdrop-filter:blur(20px);border-left:8px solid var(--red);transform:skew(-12deg);transition:.12s;animation:slam .25s backwards}
.row:before{content:counter(n,decimal-leading-zero);font:italic 900 24px "Arial Black",sans-serif;opacity:.5;width:42px;flex:none}
.row span{font:italic 800 18px "Arial Black",sans-serif;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.row small{margin-left:auto;opacity:.7;flex:none}
.row:hover{translate:12px}
.row.on{background:#fff;color:var(--ink);border-color:var(--ink);box-shadow:9px 7px 0 var(--red)}
.pic{display:grid;place-items:center;width:40px;height:40px;flex:none;font-style:normal;color:#fff;background:rgba(0,0,0,.4) center/cover;border:2px solid #fff}
.empty{padding:40px;text-align:center}
::-webkit-scrollbar{width:8px;height:6px}::-webkit-scrollbar-thumb{background:#fff}
.bg{background:var(--red)}
.bg i:nth-child(1){left:36%}
.bg i:nth-child(2){left:32%;width:3%}
.bg i:nth-child(3){background:#fff;right:-22%;bottom:-38%}
.bg:after{opacity:.4}
h1{font-size:42px;color:var(--ink);background:#fff;border:4px solid var(--ink)}
.glass{background:linear-gradient(135deg,rgba(255,255,255,.14),rgba(0,0,0,.7));border:3px solid #fff;box-shadow:12px 12px 0 var(--ink)}
.row{border:3px solid #fff;border-left:14px solid var(--red);background:rgba(0,0,0,.72);padding-block:12px}
.row span{font-size:22px}.row:before{opacity:1;color:var(--red);font-size:30px;width:52px}
.row.on{background:#fff;border-color:var(--ink);box-shadow:10px 8px 0 var(--red)}
#albums div{font-size:24px;border:3px solid #fff}
footer{position:relative;overflow:hidden}
#disc{position:absolute;width:390px;height:390px;border-radius:50%;left:-55px;top:-35px;background:repeating-radial-gradient(#0b0708 0 7px,#2b2225 8px 9px);border:3px solid #fff;opacity:.85;animation:spin 4s linear infinite paused}
@keyframes spin{to{rotate:360deg}}
.playing #disc{animation-play-state:running}
#disc:after{content:"";position:absolute;inset:47% 8% 47% 70%;background:var(--red)}
footer>:not(#disc){position:relative}
#bars{display:flex;gap:5px;height:34px;align-items:flex-end;justify-content:center;flex:none}
#bars b{width:12px;height:100%;background:#fff;transform-origin:bottom;scale:1 .18;transform:skew(-12deg)}
#bars b:nth-child(odd){background:var(--red)}
.playing #bars b{animation:bounce .5s ease-in-out infinite alternate}
#bars b:nth-child(3n){animation-duration:.33s!important}#bars b:nth-child(3n+1){animation-duration:.71s!important}
@keyframes bounce{to{scale:1 1}}
.app{outline:none}
input[type=search]{min-width:0}
.app.yt main{grid-template-columns:clamp(380px,42vw,480px) minmax(0,1fr)}
.app.yt footer{transform:none;justify-content:flex-start;overflow-y:auto;gap:10px}
.app.yt footer>*{flex:none}
.app.yt #albums{flex-wrap:wrap;max-height:96px;overflow-y:auto}
.app.yt #albums div{font-size:17px}
#screen{width:100%;aspect-ratio:16/9;min-height:200px;flex:none;border:0;background:#000}
.pic.wide{width:64px}
.app.yt .row{display:grid;grid-template-columns:34px 64px minmax(0,1fr);column-gap:12px;padding-block:8px}
.app.yt .row:before,.app.yt .row .pic{grid-row:1/3}
.app.yt .row:before{font-size:22px;width:auto}
.app.yt .row span{font-size:17px}
.app.yt .row small{margin:0;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
header button{white-space:nowrap}
#tab{background:#fff;color:var(--red)}
#tab:hover{background:var(--red);color:#fff}
.note{text-align:center;opacity:.85}
.empty p{margin:14px 0}
footer a{color:#fff;opacity:.7;text-align:center;font-size:12px}
"#;

fn app() -> Element {
    let mut player = use_signal(Player::new);
    let mut tube = use_signal(|| Tube {
        signed_in: youtube::signed_in(),
        message: "Pick a playlist".into(),
        ..Tube::default()
    });

    // Updates the time bar and moves to the next song
    use_future(move || async move {
        loop {
            tokio::time::sleep(Duration::from_millis(250)).await;
            if player.peek().playing {
                player.write().tick();
            }
            // YouTube must stay on screen while it plays
            if tube.peek().current.is_some() && dioxus::desktop::window().is_minimized() {
                tube.write().current = None;
            }
            // Go to the next video when one ends
            if let Some(id) = SERVER.get().and_then(|s| s.as_ref()).and_then(|s| s.take_ended()) {
                let mut t = tube.write();
                if let Some(i) = t.current {
                    if t.videos.get(i).is_some_and(|v| v.id == id) {
                        t.current = (i + 1 < t.videos.len()).then_some(i + 1);
                    }
                }
            }
        }
    });

    let p = player.read();
    let mut albums: Vec<String> = p.tracks.iter().map(|t| t.album.clone()).collect();
    albums.dedup();
    let rows: Vec<(usize, Track, Option<String>)> = p
        .shown()
        .into_iter()
        .map(|i| (i, p.tracks[i].clone(), p.covers.get(&p.tracks[i].path).cloned()))
        .collect();
    let selected = p.album.clone();
    let current = p.current;
    let current_path = current.map(|i| p.tracks[i].path.clone());
    let cover = current_path.as_ref().and_then(|path| p.covers.get(path).cloned());
    let (playing, shuffle, volume) = (p.playing, p.shuffle, p.volume);
    let (position, duration) = (p.position, p.duration);
    let message = p.message.clone();
    let search = p.search.clone();
    let empty = if p.tracks.is_empty() {
        "No songs yet. Press OPEN FOLDER."
    } else {
        "No matching songs"
    };
    drop(p);

    let t = tube.read();
    let on_youtube = t.open;
    let signed_in = t.signed_in;
    let tube_message = t.message.clone();
    let playlists = t.playlists.clone();
    let selected_playlist = t.selected.clone();
    let watching_index = t.current;
    let watching = t.current.and_then(|i| t.videos.get(i).cloned());
    let wanted = search.to_lowercase();
    let video_rows: Vec<(usize, Video)> = t
        .videos
        .iter()
        .cloned()
        .enumerate()
        .filter(|(_, v)| {
            v.title.to_lowercase().contains(&wanted) || v.channel.to_lowercase().contains(&wanted)
        })
        .collect();
    drop(t);

    let screen_url = watching
        .as_ref()
        .and_then(|v| server().map(|s| s.url(&v.id)))
        .unwrap_or_default();
    let mut class = String::from("app");
    if playing {
        class.push_str(" playing");
    }
    if on_youtube {
        class.push_str(" yt");
    }

    let cover_style = cover
        .as_ref()
        .map(|data| format!("background-image:url({data})"))
        .unwrap_or_default();
    let cover_song = current_path.clone();
    let remove_song = current_path.clone();

    rsx! {
        style { {CSS} }
        div {
            class: "{class}",
            tabindex: "0",
            onmounted: move |e| async move {
                let _ = e.set_focus(true).await;
            },
            onkeydown: move |e: KeyboardEvent| {
                let key = e.key();
                let video_tab = tube.peek().open;
                if key == Key::ArrowDown || key == Key::ArrowUp {
                    e.prevent_default();
                    let direction = if key == Key::ArrowDown { 1 } else { -1 };
                    if video_tab {
                        video_step(player, tube, direction);
                    } else {
                        player.write().step(direction);
                    }
                } else if key == Key::Character(" ".to_string()) && !video_tab {
                    e.prevent_default();
                    player.write().toggle();
                }
            },
            div { class: "bg", i {} i {} i {} i {} }
            main {
                header {
                    h1 { "CRIMSON DECK" }
                    input {
                        r#type: "search",
                        id: "search",
                        class: "glass",
                        placeholder: "Search",
                        value: "{search}",
                        onkeydown: move |e: KeyboardEvent| e.stop_propagation(),
                        oninput: move |e: FormEvent| player.write().search = e.value(),
                    }
                    button { id: "open", onclick: move |_| pick_folder(player), "OPEN FOLDER" }
                    button { id: "tab", onclick: move |_| toggle_youtube(tube),
                        if on_youtube { "MY MP3S" } else { "YOUTUBE" }
                    }
                }
                nav { id: "albums",
                    if on_youtube {
                        for playlist in playlists {
                            div {
                                key: "{playlist.id}",
                                class: if selected_playlist.as_ref() == Some(&playlist.id) { "on" } else { "" },
                                onclick: {
                                    let id = playlist.id.clone();
                                    move |_| load_videos(tube, id.clone())
                                },
                                "{playlist.title}"
                            }
                        }
                        if signed_in {
                            div { onclick: move |_| sign_out(tube), "Sign out" }
                        }
                    } else {
                        div {
                            class: if selected.is_none() { "on" } else { "" },
                            onclick: move |_| player.write().album = None,
                            "All songs"
                        }
                        for name in albums {
                            div {
                                key: "{name}",
                                class: if selected.as_ref() == Some(&name) { "on" } else { "" },
                                onclick: {
                                    let name = name.clone();
                                    move |_| player.write().album = Some(name.clone())
                                },
                                "{name}"
                            }
                        }
                    }
                }
                footer { class: "glass",
                    if on_youtube {
                        if let Some(video) = watching {
                            iframe {
                                id: "screen",
                                src: "{screen_url}",
                                "allow": "autoplay; encrypted-media",
                            }
                            div { id: "now", "{video.title}" }
                            div { class: "note", "{video.channel}" }
                            div { class: "line",
                                button { onclick: move |_| video_step(player, tube, -1), "PREV" }
                                button { onclick: move |_| tube.write().current = None, "STOP" }
                                button { onclick: move |_| video_step(player, tube, 1), "NEXT" }
                            }
                        } else {
                            div { class: "note", "Pick a video. It stays on screen while it plays." }
                        }
                        a { href: "https://www.youtube.com/t/terms", "YouTube Terms of Service" }
                    } else {
                        div { id: "disc" }
                        div {
                            id: "cover",
                            style: "{cover_style}",
                            title: "Click to choose a picture. Right-click to remove it.",
                            onclick: move |_| {
                                if let Some(song) = cover_song.clone() {
                                    pick_picture(player, song);
                                }
                            },
                            oncontextmenu: move |e: MouseEvent| {
                                e.prevent_default();
                                if let Some(song) = remove_song.clone() {
                                    player.write().set_cover(song, None);
                                }
                            },
                            if cover.is_none() { "+" }
                        }
                        div { id: "now", "{message}" }
                        div { id: "bars",
                            for n in 0..12 {
                                b { key: "{n}" }
                            }
                        }
                        div { class: "line",
                            span { {clock(position)} }
                            input {
                                r#type: "range",
                                id: "seek",
                                min: "0",
                                max: "{duration}",
                                step: "0.1",
                                value: "{position}",
                                onkeydown: move |e: KeyboardEvent| e.stop_propagation(),
                                oninput: move |e: FormEvent| {
                                    if let Ok(seconds) = e.value().parse::<f64>() {
                                        player.write().seek(seconds);
                                    }
                                },
                            }
                            span { {clock(duration)} }
                        }
                        div { class: "line",
                            button { onclick: move |_| player.write().step(-1), "PREV" }
                            button { id: "play", onclick: move |_| player.write().toggle(),
                                if playing { "PAUSE" } else { "PLAY" }
                            }
                            button { onclick: move |_| player.write().step(1), "NEXT" }
                        }
                        div { class: "line",
                            button {
                                class: if shuffle { "on" } else { "" },
                                onclick: move |_| {
                                    let on = player.peek().shuffle;
                                    player.write().shuffle = !on;
                                },
                                "SHUFFLE"
                            }
                            input {
                                r#type: "range",
                                id: "vol",
                                min: "0",
                                max: "1",
                                step: "0.01",
                                value: "{volume}",
                                title: "Volume",
                                onkeydown: move |e: KeyboardEvent| e.stop_propagation(),
                                oninput: move |e: FormEvent| {
                                    if let Ok(v) = e.value().parse::<f32>() {
                                        player.write().set_volume(v);
                                    }
                                },
                            }
                        }
                    }
                }
                section { id: "list",
                    if on_youtube {
                        if !signed_in {
                            div { class: "empty",
                                p { "Connect your Google account to see your YouTube playlists." }
                                button { onclick: move |_| connect(tube), "CONNECT" }
                                p { "{tube_message}" }
                            }
                        } else if video_rows.is_empty() {
                            div { class: "empty", "{tube_message}" }
                        }
                        for (index, video) in video_rows {
                            div {
                                key: "{index}-{video.id}",
                                class: if watching_index == Some(index) { "row on" } else { "row" },
                                onclick: move |_| watch(player, tube, index),
                                i { class: "pic wide", style: "background-image:url({video.thumb})" }
                                span { "{video.title}" }
                                small { "{video.channel}" }
                            }
                        }
                    } else {
                        if rows.is_empty() {
                            div { class: "empty", "{empty}" }
                        }
                        for (index, track, art) in rows {
                            div {
                                key: "{track.path}",
                                class: if current == Some(index) { "row on" } else { "row" },
                                onclick: move |_| {
                                    let mut p = player.write();
                                    p.queue = p.shown();
                                    p.play(index);
                                },
                                i {
                                    class: "pic",
                                    title: "Click to choose a picture. Right-click to remove it.",
                                    style: art.as_ref().map(|d| format!("background-image:url({d})")).unwrap_or_default(),
                                    onclick: {
                                        let song = track.path.clone();
                                        move |e: MouseEvent| {
                                            e.stop_propagation();
                                            pick_picture(player, song.clone());
                                        }
                                    },
                                    oncontextmenu: {
                                        let song = track.path.clone();
                                        move |e: MouseEvent| {
                                            e.prevent_default();
                                            e.stop_propagation();
                                            player.write().set_cover(song.clone(), None);
                                        }
                                    },
                                    if art.is_none() { "+" }
                                }
                                span { "{track.title}" }
                                small { "{track.album}" }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn main() {
    let window = WindowBuilder::new()
        .with_title("Crimson Deck")
        .with_inner_size(LogicalSize::new(1100.0, 720.0))
        .with_min_inner_size(LogicalSize::new(900.0, 640.0));
    LaunchBuilder::desktop()
        .with_cfg(Config::new().with_window(window).with_menu(None))
        .launch(app);
}
