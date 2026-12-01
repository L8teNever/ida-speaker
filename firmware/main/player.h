// Wiedergabe: Ringpuffer (PSRAM) zwischen WebSocket und Lautsprecher.
// Der Server schickt im Echtzeit-Takt; das Board puffert ~150 ms vor und spielt sonst Stille,
// damit der Lautsprecher nie aussetzt und die Echo-Referenz zeitlich passt.
#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

void player_start(void);
void player_push(const uint8_t *pcm, size_t bytes); // Mono, 16 Bit, 16 kHz
void player_flush(void);                             // sofort still ("stop")
bool player_active(void);                            // spielt gerade etwas
