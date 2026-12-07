//! Ende-zu-Ende: ein simuliertes Board und ein gespieltes IDA, dazwischen der echte Server.

use crate::room::{CallPhase, Hub};
use crate::web;
use axum::Router;
use axum::extract::State;
use axum::extract::ws::{Message as AMsg, WebSocket, WebSocketUpgrade};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

type Tickets = Arc<Mutex<Vec<(String, String, Value)>>>;

/// Gespieltes IDA: Ticket, dann `/live` mit einer Sekunde Stimme am Stück, nach 0,7 s `interrupted`, nach 1,0 s `end`.
async fn fake_ida() -> (SocketAddr, Tickets) {
    let tickets: Tickets = Default::default();
    let app = Router::new()
        .route(
            "/device/ticket",
            post(
                |State(t): State<Tickets>, h: HeaderMap, axum::Json(b): axum::Json<Value>| async move {
                    let g = |k: &str| h.get(k).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
                    t.lock().unwrap().push((g("x-device-name"), g("x-device-key"), b));
                    axum::Json(json!({ "ticket": "t1", "name": "Stella" }))
                },
            ),
        )
        .route("/live", get(|ws: WebSocketUpgrade| async move { ws.on_upgrade(live) }))
        .with_state(tickets.clone());
    async fn live(mut ws: WebSocket) {
        let _ = ws
            .send(AMsg::text(r#"{"type":"ready","rate":24000}"#))
            .await;
        // Warten, bis das Mikrofon etwas schickt
        loop {
            match ws.recv().await {
                Some(Ok(AMsg::Binary(_))) => break,
                Some(Ok(_)) => {}
                _ => return,
            }
        }
        let voice: Vec<u8> = (0..24_000)
            .flat_map(|i| ((i % 100) as i16 * 50).to_le_bytes())
            .collect();
        let _ = ws.send(AMsg::binary(voice)).await; // eine Sekunde, auf einmal
        let _ = ws
            .send(AMsg::text(
                r#"{"type":"text","who":"stella","text":"Hallo"}"#,
            ))
            .await;
        tokio::time::sleep(Duration::from_millis(700)).await;
        let _ = ws.send(AMsg::text(r#"{"type":"interrupted"}"#)).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let _ = ws
            .send(AMsg::text(r#"{"type":"end","reason":"fertig"}"#))
            .await;
        while let Some(Ok(_)) = ws.recv().await {}
    }
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (addr, tickets)
}

async fn server(ida: SocketAddr) -> (Arc<Hub>, SocketAddr) {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("ida-server-test-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let hub = Hub::load(dir);
    let mut s = hub.settings();
    s.ida.url = format!("http://{ida}");
    s.ida.device_key = "geheim".into();
    s.prompt = "Allgemein.".into();
    s.tones = false;
    hub.save_settings(s).unwrap();
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let app = web::router(hub.clone());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (hub, addr)
}

#[derive(Debug, Clone, PartialEq)]
enum Ev {
    Text(Value),
    Pcm(usize),
}

type Board =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn board(addr: SocketAddr, id: &str, name: &str) -> Board {
    board_with_token(addr, id, name, "").await
}

async fn board_with_token(addr: SocketAddr, id: &str, name: &str, token: &str) -> Board {
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/board"))
        .await
        .unwrap();
    ws.send(Message::text(
        json!({ "type": "hello", "id": id, "name": name, "version": "test", "token": token })
            .to_string(),
    ))
    .await
    .unwrap();
    ws
}

#[tokio::test]
async fn schluessel_fuer_boards() {
    let (ida, _tickets) = fake_ida().await;
    let (hub, addr) = server(ida).await;
    *hub.board_token.lock().unwrap() = "richtig".into();
    for token in ["", "falsch"] {
        let mut ws = board_with_token(addr, "AA:BB:CC:09", "Flur", token).await;
        let first = tokio::time::timeout(Duration::from_secs(2), ws.next()).await;
        assert!(
            !matches!(first, Ok(Some(Ok(Message::Text(_))))),
            "ohne richtigen Schlüssel kein welcome ({token:?})"
        );
    }
    assert!(
        hub.rooms().is_empty(),
        "abgewiesene Boards bekommen keinen Raum"
    );
    let mut ws = board_with_token(addr, "AA:BB:CC:09", "Flur", "richtig").await;
    let Some(Ok(Message::Text(w))) = ws.next().await else {
        panic!("kein welcome mit richtigem Schlüssel")
    };
    assert!(w.contains("welcome"));
    assert_eq!(hub.rooms().len(), 1);
}

#[tokio::test]
async fn gespraech_mit_takt_und_stopp() {
    let (ida, tickets) = fake_ida().await;
    let (hub, addr) = server(ida).await;
    let mut ws = board(addr, "AA:BB:CC:01", "Küche").await;

    let Some(Ok(Message::Text(w))) = ws.next().await else {
        panic!("kein welcome")
    };
    let w: Value = serde_json::from_str(&w).unwrap();
    assert_eq!(
        (w["type"].as_str(), w["room"].as_str()),
        (Some("welcome"), Some("Küche"))
    );
    assert_eq!(hub.rooms().len(), 1);
    {
        let r = hub.room("aa-bb-cc-01").expect("Raum aus der MAC");
        r.cfg.lock().unwrap().prompt = "Küche.".into();
    }

    ws.send(Message::text(r#"{"type":"wake"}"#)).await.unwrap();
    // Mikrofon schicken (Stille, 20-ms-Blöcke), während wir mitlesen
    let (mut sink, mut stream) = ws.split();
    let mic = tokio::spawn(async move {
        for _ in 0..400 {
            if sink.send(Message::binary(vec![0u8; 640])).await.is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        sink
    });
    let mut events = Vec::new();
    let end = Instant::now() + Duration::from_secs(8);
    let mut talked = false;
    while let Ok(Some(Ok(m))) = tokio::time::timeout_at(end.into(), stream.next()).await {
        let ev = match m {
            Message::Text(t) => Ev::Text(serde_json::from_str(&t).unwrap()),
            Message::Binary(b) => Ev::Pcm(b.len()),
            _ => continue,
        };
        let done = matches!(&ev, Ev::Text(v) if talked && v["state"] == "idle");
        talked |= matches!(&ev, Ev::Text(v) if v["state"] == "talking");
        events.push(ev);
        if done {
            break;
        }
    }
    mic.abort();

    let states: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            Ev::Text(v) if v["type"] == "state" => v["state"].as_str(),
            _ => None,
        })
        .collect();
    let pos = |s: &str| {
        states
            .iter()
            .position(|x| *x == s)
            .unwrap_or_else(|| panic!("{s} fehlt in {states:?}"))
    };
    // „connecting“ kann fehlen, wenn das gespielte IDA schneller antwortet als ein 20-ms-Takt
    let connecting_ok = !states.contains(&"connecting") || pos("connecting") < pos("listening");
    assert!(
        connecting_ok && pos("listening") < pos("talking"),
        "{states:?}"
    );
    assert_eq!(states.last(), Some(&"idle"), "{states:?}");

    // Stimme kam im Echtzeit-Takt (kleine Blöcke), nicht als ein Brocken, und nach `stop` nichts mehr
    let stop = events
        .iter()
        .position(|e| matches!(e, Ev::Text(v) if v["type"] == "stop"))
        .expect("stop fehlt");
    let before: usize = events[..stop]
        .iter()
        .filter_map(|e| if let Ev::Pcm(n) = e { Some(*n) } else { None })
        .sum();
    assert!(
        events[..stop]
            .iter()
            .all(|e| !matches!(e, Ev::Pcm(n) if *n > 640)),
        "Block zu groß"
    );
    assert!(
        (20_000..40_000).contains(&before),
        "bis zum Stopp {before} Bytes (Takt: etwa 33600)"
    );
    assert!(
        events[stop..].iter().all(|e| !matches!(e, Ev::Pcm(_))),
        "Ton nach stop"
    );

    let t = tickets.lock().unwrap();
    assert_eq!(t.len(), 1);
    assert_eq!((t[0].0.as_str(), t[0].1.as_str()), ("kueche", "geheim"));
    assert_eq!(t[0].2["prompt"], "Allgemein.\n\nKüche.");
    assert_eq!(t[0].2["oneshot"], true); // ein Wake-Word = ein Befehl
    drop(t);

    let room = hub.room("aa-bb-cc-01").unwrap();
    assert!(room.info.lock().unwrap().last_result.contains("fertig"));
    assert_eq!(*room.call.lock().unwrap(), CallPhase::Idle);
}

#[tokio::test]
async fn board_weg_beendet_gespraech_und_neues_board_ersetzt_altes() {
    let (ida, _t) = fake_ida().await;
    let (hub, addr) = server(ida).await;
    let mut a = board(addr, "x1", "Zimmer").await;
    a.next().await.unwrap().unwrap(); // welcome
    a.send(Message::text(r#"{"type":"wake"}"#)).await.unwrap();
    a.send(Message::binary(vec![0u8; 1280])).await.unwrap();
    let room = hub.room("x1").unwrap();
    for _ in 0..50 {
        if *room.call.lock().unwrap() == CallPhase::Active {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(*room.call.lock().unwrap(), CallPhase::Active);
    drop(a); // Board fällt aus
    for _ in 0..60 {
        if *room.call.lock().unwrap() == CallPhase::Idle {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(*room.call.lock().unwrap(), CallPhase::Idle);
    assert!(!room.connected());
    assert!(
        room.info
            .lock()
            .unwrap()
            .last_result
            .contains("Board getrennt")
    );

    // Zwei Verbindungen mit derselben Kennung: die neuere gewinnt, die ältere wird geschlossen
    let mut old = board(addr, "x1", "").await;
    old.next().await.unwrap().unwrap();
    let mut new = board(addr, "X1", "").await;
    new.next().await.unwrap().unwrap();
    let closed = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            match old.next().await {
                None | Some(Err(_)) | Some(Ok(Message::Close(_))) => return true,
                _ => {}
            }
        }
    })
    .await;
    assert_eq!(closed, Ok(true));
    assert!(room.connected());
    assert_eq!(hub.rooms().len(), 1);
}

#[tokio::test]
async fn timer_klingelt_ueber_das_board() {
    let (ida, _t) = fake_ida().await;
    let (hub, addr) = server(ida).await;
    let mut ws = board(addr, "t1", "Bad").await;
    ws.next().await.unwrap().unwrap();
    tokio::spawn(crate::timers::run(hub.clone()));
    let room = hub.room("t1").unwrap();
    crate::timers::set(&hub, &room, "Eier", crate::room::now_s() + 1, false);
    assert_eq!(room.timer_list().len(), 1);
    assert!(hub.dir.join("timers.json").exists());
    // Restzeit für den Countdown am Ring, danach (fällig) „kein Timer“, dann der Klingelton
    let mut lefts = Vec::new();
    let got = tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            match ws.next().await {
                Some(Ok(Message::Binary(b))) => return b.len(),
                Some(Ok(Message::Text(t))) => {
                    let v: serde_json::Value = serde_json::from_str(&t).unwrap();
                    if v["type"] == "timer" {
                        lefts.push(v["left"].as_u64().unwrap());
                        assert!(v["total"].as_u64().unwrap() >= v["left"].as_u64().unwrap());
                    }
                }
                _ => {}
            }
        }
    })
    .await;
    assert!(lefts.len() >= 2 && lefts[0] <= 1, "{lefts:?}");
    assert_eq!(lefts.last(), Some(&0), "{lefts:?}");
    assert!(got.is_ok(), "Klingelton kam nicht");
    assert!(room.ringing.load(std::sync::atomic::Ordering::Relaxed));
    // Beim Klingeln bleibt das Wake-Word am Board an (nicht "talking", auch während der Ton läuft)
    assert_eq!(room.state_name(), "ringing");
    assert!(room.timer_list().is_empty());
    // Wake-Word (bzw. Taste) beendet das Klingeln, stumm geschaltet die Taste mit „unmute“
    for (muted, msg) in [
        (false, r#"{"type":"wake"}"#),
        (true, r#"{"type":"button","action":"unmute"}"#),
    ] {
        let ringing = || room.ringing.load(std::sync::atomic::Ordering::SeqCst);
        crate::board::set_muted(&room, muted);
        room.ringing
            .store(true, std::sync::atomic::Ordering::SeqCst);
        ws.send(Message::text(msg)).await.unwrap();
        for _ in 0..40 {
            if !ringing() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(!ringing(), "klingelt nach {msg} weiter");
        // Danach sagt das Board „Timer ist aus.“
        assert!(room.playing(), "keine Ansage nach {msg}");
    }
}

#[tokio::test]
async fn station_bekommt_antwort_karte() {
    let (ida, _tickets) = fake_ida().await;
    let (_hub, addr) = server(ida).await;
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/board"))
        .await
        .unwrap();
    let hello = json!({ "type": "hello", "id": "AA:BB:CC:07", "name": "Büro", "version": "test", "screen": true });
    ws.send(Message::text(hello.to_string())).await.unwrap();
    ws.send(Message::text(r#"{"type":"wake"}"#)).await.unwrap();
    let (mut sink, mut stream) = ws.split();
    let mic = tokio::spawn(async move {
        for _ in 0..400 {
            if sink.send(Message::binary(vec![0u8; 640])).await.is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        sink
    });
    let mut talk = Vec::new();
    let end = Instant::now() + Duration::from_secs(8);
    while let Ok(Some(Ok(m))) = tokio::time::timeout_at(end.into(), stream.next()).await {
        let Message::Text(t) = m else { continue };
        let v: Value = serde_json::from_str(&t).unwrap();
        if v["type"] == "talk" {
            let done = v["end"] == true;
            talk.push(v);
            if done {
                break;
            }
        }
    }
    mic.abort();
    assert_eq!(
        talk.first().map(|v| v["start"] == true),
        Some(true),
        "{talk:?}"
    );
    assert!(talk.iter().any(|v| v["answer"] == "Hallo"), "{talk:?}");
    assert_eq!(
        talk.last().map(|v| v["end"] == true),
        Some(true),
        "{talk:?}"
    );
}
