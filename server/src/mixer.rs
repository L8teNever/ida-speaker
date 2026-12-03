//! Taktgeber pro Raum: IDA schickt Stimme schneller als in Echtzeit, das Board hat nur einen kleinen Puffer.
//! Darum geht der Ton in 20-ms-Blöcken im Echtzeit-Takt zum Board. So wirkt „Stopp“ sofort,
//! und die Warteschlange zeigt, ob gerade etwas gespielt wird. Spotify-Musik wird dabei daruntergemischt.

use crate::room::Room;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

pub async fn run(room: Arc<Room>) {
    let mut tick = tokio::time::interval(Duration::from_millis(20));
    while !room.removed.load(Ordering::Relaxed) {
        tick.tick().await;
        room.speech_tick();
        if !room.connected() {
            // Ohne Board gibt es niemanden, der zuhört: nichts anstauen
            room.clear_queue_quiet();
            room.drop_music_block();
            continue;
        }
        room.pump();
        room.announce(room.state_name());
    }
}
