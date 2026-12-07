//! Fotos für den Fotorahmen der IDA Station. Hochgeladen wird auf `/fotos` (liegt hinter dem Cloudflare-Login der
//! Server-Website). Die Seite verkleinert jedes Bild im Browser auf das Display (800×480) und schickt JPEG.
//! Die Station holt Liste und Bilder über ihre Verbindung (`photo`: list, get).

use crate::room::Hub;
use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use serde_json::{Value, json};
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;

const MAX_BYTES: usize = 600 * 1024;
const MAX_PHOTOS: usize = 100;

pub fn routes() -> Router<Arc<Hub>> {
    Router::new()
        .route(
            "/fotos",
            get(|| async { Html(include_str!("photos.html")) }),
        )
        .route("/fotos/list", get(list))
        .route("/fotos/upload", post(upload))
        .route("/fotos/{id}", get(image).delete(remove))
        // dasselbe für IDA, das nur `/api/` durchreicht und Bilder als JSON schickt
        .route("/api/photos", get(list).post(upload_json))
        .route("/api/photos/{id}", get(image).delete(remove_api))
}

fn dir(data: &FsPath) -> PathBuf {
    data.join("photos")
}

/// Nur Ziffern: so heißen die Dateien, mehr kann niemand ansprechen
fn valid(id: &str) -> bool {
    !id.is_empty() && id.len() <= 20 && id.bytes().all(|b| b.is_ascii_digit())
}

pub fn ids(data: &FsPath) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir(data))
        .map(|d| {
            d.flatten()
                .filter_map(|e| {
                    e.file_name()
                        .to_str()?
                        .strip_suffix(".jpg")
                        .map(String::from)
                })
                .filter(|id| valid(id))
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

fn read(data: &FsPath, id: &str) -> Option<Vec<u8>> {
    valid(id)
        .then(|| std::fs::read(dir(data).join(format!("{id}.jpg"))).ok())
        .flatten()
}

fn save(data: &FsPath, bytes: &[u8], stamp: u128) -> Result<String, &'static str> {
    if bytes.len() > MAX_BYTES {
        return Err("Bild ist zu groß");
    }
    if !bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return Err("Das ist kein JPEG");
    }
    if ids(data).len() >= MAX_PHOTOS {
        return Err("Mehr als 100 Fotos gehen nicht, lösche erst welche");
    }
    std::fs::create_dir_all(dir(data)).map_err(|_| "Ordner lässt sich nicht anlegen")?;
    let mut n = stamp;
    while dir(data).join(format!("{n}.jpg")).exists() {
        n += 1;
    }
    std::fs::write(dir(data).join(format!("{n}.jpg")), bytes)
        .map_err(|_| "Speichern ging nicht")?;
    Ok(n.to_string())
}

pub fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn unbase64(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    let (mut acc, mut bits) = (0u32, 0);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => return None,
        };
        acc = (acc << 6 | v as u32) & 0xff_ffff;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// Antwort an die Station: `list` → alle Namen, `get` → ein Bild
pub fn station(data: &FsPath, action: &str, id: &str) -> Value {
    if action == "get" {
        let image = read(data, id).map(|b| base64(&b)).unwrap_or_default();
        json!({"type": "photo", "id": id, "data": image})
    } else {
        json!({"type": "photos", "ids": ids(data)})
    }
}

async fn list(State(hub): State<Arc<Hub>>) -> Json<Value> {
    Json(json!({"ids": ids(&hub.dir)}))
}

/// Ändern nur mit eigenem Kopf: so kann keine fremde Seite im Browser etwas hochladen oder löschen
fn from_page(h: &HeaderMap) -> bool {
    h.contains_key("x-fotos")
}

async fn upload(State(hub): State<Arc<Hub>>, headers: HeaderMap, body: Bytes) -> Response {
    if !from_page(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    store(&hub, &body)
}

#[derive(serde::Deserialize)]
struct Upload {
    /// JPEG als Base64
    data: String,
}

/// `Json` verlangt `content-type: application/json`; das darf eine fremde Seite nicht ohne Erlaubnis schicken
async fn upload_json(State(hub): State<Arc<Hub>>, Json(u): Json<Upload>) -> Response {
    match unbase64(&u.data) {
        Some(bytes) => store(&hub, &bytes),
        None => (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "Das ist kein Bild"})),
        )
            .into_response(),
    }
}

fn store(hub: &Hub, bytes: &[u8]) -> Response {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    match save(&hub.dir, bytes, stamp) {
        Ok(id) => Json(json!({"id": id})).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"error": e}))).into_response(),
    }
}

async fn image(State(hub): State<Arc<Hub>>, Path(id): Path<String>) -> Response {
    match read(&hub.dir, &id) {
        Some(b) => ([(header::CONTENT_TYPE, "image/jpeg")], b).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn remove(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> StatusCode {
    if !from_page(&headers) {
        return StatusCode::FORBIDDEN;
    }
    delete(&hub, &id)
}

async fn remove_api(State(hub): State<Arc<Hub>>, Path(id): Path<String>) -> StatusCode {
    delete(&hub, &id)
}

fn delete(hub: &Hub, id: &str) -> StatusCode {
    if valid(id) && std::fs::remove_file(dir(&hub.dir).join(format!("{id}.jpg"))).is_ok() {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::NOT_FOUND
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speichern_und_holen() {
        let tmp = std::env::temp_dir().join(format!("ida-photos-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        assert!(save(&tmp, b"GIF89a", 1).is_err());
        let a = save(&tmp, &[0xff, 0xd8, 0xff, 1], 5).unwrap();
        let b = save(&tmp, &[0xff, 0xd8, 0xff, 2], 5).unwrap();
        assert_eq!((a.as_str(), b.as_str()), ("5", "6"));
        assert_eq!(station(&tmp, "list", "")["ids"], json!(["5", "6"]));
        assert_eq!(station(&tmp, "get", "5")["data"], "/9j/AQ==");
        assert_eq!(station(&tmp, "get", "../rooms")["data"], "");
        assert_eq!(base64(b"Ma"), "TWE=");
        assert_eq!(base64(b"Man"), "TWFu");
        assert_eq!(unbase64("/9j/AQ==").unwrap(), [0xff, 0xd8, 0xff, 1]);
        assert!(unbase64("data:image").is_none());
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
