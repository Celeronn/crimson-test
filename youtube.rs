// Google sign-in, your playlists, and the small local page that holds the player.
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const API: &str = "https://www.googleapis.com/youtube/v3/";
const SCOPE: &str = "https://www.googleapis.com/auth/youtube.readonly";
const LIKED: &str = "liked";
const EXPIRED: &str = "Your sign-in ended. Press CONNECT again.";

#[derive(Clone)]
pub struct Playlist {
    pub id: String,
    pub title: String,
}

#[derive(Clone)]
pub struct Video {
    pub id: String,
    pub title: String,
    pub channel: String,
    pub thumb: String,
}

// Your Google client file stays on your PC. It is never part of the code.
fn client() -> Result<(String, String), String> {
    let text = fs::read_to_string(crate::data_file("google.json"))
        .map_err(|_| "Add your Google file first")?;
    let json: Value = serde_json::from_str(&text).map_err(|_| "That is not a Google client file")?;
    match (
        json["installed"]["client_id"].as_str(),
        json["installed"]["client_secret"].as_str(),
    ) {
        (Some(id), Some(secret)) => Ok((id.to_string(), secret.to_string())),
        _ => Err("Pick the file of a Desktop app client".into()),
    }
}

pub fn has_client() -> bool {
    client().is_ok()
}

pub fn save_client(path: &Path) -> Result<(), String> {
    let text = fs::read_to_string(path).map_err(|e| e.to_string())?;
    let json: Value = serde_json::from_str(&text).map_err(|_| "That is not a Google client file")?;
    if json["installed"]["client_id"].as_str().is_none() {
        return Err("Pick the file of a Desktop app client".into());
    }
    fs::write(crate::data_file("google.json"), text).map_err(|e| e.to_string())
}

pub fn forget_client() {
    let _ = fs::remove_file(crate::data_file("google.json"));
}

pub fn signed_in() -> bool {
    crate::data_file("token.txt").exists()
}

pub fn sign_out() {
    if let Ok(token) = fs::read_to_string(crate::data_file("token.txt")) {
        let _ = agent()
            .post("https://oauth2.googleapis.com/revoke")
            .send_form(&[("token", token.as_str())]);
    }
    let _ = fs::remove_file(crate::data_file("token.txt"));
    forget_client();
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(20))
        .build()
}

fn describe(error: ureq::Error) -> String {
    match error {
        ureq::Error::Status(code, response) => {
            let json: Value = response.into_json().unwrap_or_default();
            if json["error"].as_str() == Some("invalid_grant") {
                return EXPIRED.into();
            }
            let text = json["error"]["message"]
                .as_str()
                .or(json["error_description"].as_str())
                .or(json["error"].as_str())
                .unwrap_or("request failed");
            format!("Google said {code}: {text}")
        }
        other => format!("No connection: {other}"),
    }
}

fn token_request(form: &[(&str, &str)]) -> Result<Value, String> {
    agent()
        .post("https://oauth2.googleapis.com/token")
        .send_form(form)
        .map_err(describe)?
        .into_json()
        .map_err(|e| e.to_string())
}

fn access_token() -> Result<String, String> {
    let (id, secret) = client()?;
    let refresh = fs::read_to_string(crate::data_file("token.txt"))
        .map_err(|_| "Press CONNECT to sign in")?;
    let json = token_request(&[
        ("client_id", id.as_str()),
        ("client_secret", secret.as_str()),
        ("refresh_token", refresh.as_str()),
        ("grant_type", "refresh_token"),
    ])
    .map_err(|message| {
        if message == EXPIRED {
            let _ = fs::remove_file(crate::data_file("token.txt"));
        }
        message
    })?;
    match json["access_token"].as_str() {
        Some(token) => Ok(token.to_string()),
        None => Err("Google did not send a token".into()),
    }
}

fn random() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::getrandom(&mut bytes).map_err(|e| e.to_string())?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

// Opens your browser for Google sign-in and waits for the answer
pub fn sign_in() -> Result<(), String> {
    let (id, secret) = client()?;
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let redirect = format!("http://127.0.0.1:{port}");
    let verifier = random()?;
    let state = random()?;
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let url = url::Url::parse_with_params(
        "https://accounts.google.com/o/oauth2/v2/auth",
        &[
            ("client_id", id.as_str()),
            ("redirect_uri", redirect.as_str()),
            ("response_type", "code"),
            ("scope", SCOPE),
            ("state", state.as_str()),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
            ("access_type", "offline"),
            ("prompt", "consent"),
        ],
    )
    .map_err(|e| e.to_string())?;
    webbrowser::open(url.as_str()).map_err(|e| e.to_string())?;
    let code = wait_for_code(&listener, &state)?;
    let json = token_request(&[
        ("client_id", id.as_str()),
        ("client_secret", secret.as_str()),
        ("code", code.as_str()),
        ("code_verifier", verifier.as_str()),
        ("redirect_uri", redirect.as_str()),
        ("grant_type", "authorization_code"),
    ])?;
    let refresh = json["refresh_token"]
        .as_str()
        .ok_or("Google did not send a sign-in token")?;
    fs::write(crate::data_file("token.txt"), refresh).map_err(|e| e.to_string())
}

fn wait_for_code(listener: &TcpListener, state: &str) -> Result<String, String> {
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let deadline = Instant::now() + Duration::from_secs(180);
    while Instant::now() < deadline {
        let Ok((mut stream, _)) = listener.accept() else {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        };
        let Some(target) = request_target(&mut stream) else {
            continue;
        };
        let Ok(url) = url::Url::parse(&format!("http://127.0.0.1{target}")) else {
            continue;
        };
        let find = |name: &str| {
            url.query_pairs()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.into_owned())
        };
        if find("state").as_deref() != Some(state) {
            continue;
        }
        respond(
            &mut stream,
            "<h2>Done. Close this tab and go back to Crimson Deck.</h2>",
        );
        return find("code").ok_or_else(|| "Sign-in was cancelled".into());
    }
    Err("Sign-in took too long. Try again.".into())
}

// Reads the address asked for by a browser request
fn request_target(stream: &mut TcpStream) -> Option<String> {
    stream.set_nonblocking(false).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(3))).ok()?;
    let mut buffer = [0u8; 8192];
    let length = stream.read(&mut buffer).ok()?;
    let text = String::from_utf8_lossy(&buffer[..length]);
    let mut words = text.split_whitespace();
    if words.next()? != "GET" {
        return None;
    }
    words.next().map(String::from)
}

fn respond(stream: &mut TcpStream, body: &str) {
    let page = format!("<!DOCTYPE html><meta charset=\"utf-8\">{body}");
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nReferrer-Policy: strict-origin-when-cross-origin\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{page}",
        page.len()
    );
}

// Reads every page of a list, up to 500 items
fn list(token: &str, what: &str, params: &[(&str, &str)]) -> Result<Vec<Value>, String> {
    let mut items = Vec::new();
    let mut next = String::new();
    for _ in 0..10 {
        let mut request = agent()
            .get(&format!("{API}{what}"))
            .set("Authorization", &format!("Bearer {token}"))
            .query("part", "snippet")
            .query("maxResults", "50");
        for (name, value) in params {
            request = request.query(name, value);
        }
        if !next.is_empty() {
            request = request.query("pageToken", &next);
        }
        let json: Value = request
            .call()
            .map_err(describe)?
            .into_json()
            .map_err(|e| e.to_string())?;
        items.extend(json["items"].as_array().cloned().unwrap_or_default());
        match json["nextPageToken"].as_str() {
            Some(page) => next = page.to_string(),
            None => break,
        }
    }
    Ok(items)
}

fn string(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

pub fn playlists() -> Result<Vec<Playlist>, String> {
    let token = access_token()?;
    let mut all = vec![Playlist {
        id: LIKED.into(),
        title: "Liked videos".into(),
    }];
    for item in list(&token, "playlists", &[("mine", "true")])? {
        all.push(Playlist {
            id: string(&item["id"]),
            title: string(&item["snippet"]["title"]),
        });
    }
    Ok(all)
}

pub fn videos(playlist: &str) -> Result<Vec<Video>, String> {
    let token = access_token()?;
    let liked = playlist == LIKED;
    let items = if liked {
        list(&token, "videos", &[("myRating", "like")])?
    } else {
        list(&token, "playlistItems", &[("playlistId", playlist)])?
    };
    Ok(items.iter().filter_map(|item| video(item, liked)).collect())
}

fn video(item: &Value, liked: bool) -> Option<Video> {
    let snippet = &item["snippet"];
    let (id, channel) = if liked {
        (&item["id"], &snippet["channelTitle"])
    } else {
        (
            &snippet["resourceId"]["videoId"],
            &snippet["videoOwnerChannelTitle"],
        )
    };
    Some(Video {
        id: id.as_str()?.to_string(),
        title: string(&snippet["title"]),
        // Deleted and private videos have no channel, so they are skipped
        channel: channel.as_str()?.trim_end_matches(" - Topic").to_string(),
        thumb: string(&snippet["thumbnails"]["default"]["url"]),
    })
}

// YouTube's official player. It tells the app when a video ends.
const PAGE: &str = r#"<style>html,body,#player{margin:0;width:100%;height:100%;overflow:hidden;background:#000}</style>
<div id="player"></div>
<script src="https://www.youtube.com/iframe_api"></script>
<script>
function done() { fetch('/ended?v=VIDEO_ID'); }
function onYouTubeIframeAPIReady() {
  new YT.Player('player', {
    width: '100%', height: '100%', videoId: 'VIDEO_ID',
    playerVars: { autoplay: 1, rel: 0 },
    events: {
      onStateChange: e => { if (e.data === 0) done(); },
      onError: e => { if ([100, 101, 150].includes(e.data)) done(); }
    }
  });
}
</script>"#;

// A tiny web page on your own PC that holds the player
pub struct PlayerServer {
    port: u16,
    ended: Arc<Mutex<Option<String>>>,
}

impl PlayerServer {
    pub fn start() -> Option<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").ok()?;
        let port = listener.local_addr().ok()?.port();
        let ended = Arc::new(Mutex::new(None));
        let shared = ended.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let shared = shared.clone();
                std::thread::spawn(move || serve(stream, shared));
            }
        });
        Some(PlayerServer { port, ended })
    }

    pub fn url(&self, id: &str) -> String {
        format!("http://localhost:{}/play?v={id}", self.port)
    }

    // The id of a video that just finished, if any
    pub fn take_ended(&self) -> Option<String> {
        self.ended.lock().ok()?.take()
    }
}

fn serve(mut stream: TcpStream, ended: Arc<Mutex<Option<String>>>) {
    let Some(target) = request_target(&mut stream) else {
        return;
    };
    let Some((path, id)) = target.split_once("?v=") else {
        return;
    };
    // Only real video ids may go into the page
    if !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return;
    }
    if path == "/play" {
        respond(&mut stream, &PAGE.replace("VIDEO_ID", id));
    } else if path == "/ended" {
        if let Ok(mut last) = ended.lock() {
            *last = Some(id.to_string());
        }
        respond(&mut stream, "");
    }
}
