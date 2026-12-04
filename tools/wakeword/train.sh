#!/usr/bin/env bash
# Trainiert ein eigenes Wake-Word mit microWakeWord auf einer NVIDIA-GPU (Linux oder WSL2-Ubuntu).
#
#   curl -fsSL https://raw.githubusercontent.com/L8teNever/ida-speaker/main/tools/wakeword/train.sh -o ~/train-wakeword.sh
#   bash ~/train-wakeword.sh stella                # "Hey Stella", "Okay Stella", "Hallo Stella"
#   bash ~/train-wakeword.sh stella-stop           # "Stella stop/stopp/aus", "Stop/Stopp/Aus Stella" (zum Abbrechen)
#   bash ~/train-wakeword.sh stella stella-stop    # beide nacheinander
#   bash ~/train-wakeword.sh stella --bis 18:00    # Schrittzahl so, dass es bis 18 Uhr fertig ist
#
# Eigene Aufnahmen (optional, macht es deutlich besser): Audiodateien in C:\stella-aufnahmen (WSL) bzw.
# <arbeitsordner>/aufnahmen legen, Unterordner wecken / stopp / anderes. Zwischen den Rufen 2 s Pause.
#
# Läuft in tmux (Sitzung "ww-<profil>", wieder ansehen: tmux attach -t ww-stella). Bricht es ab,
# einfach nochmal starten: fertige Schritte werden übersprungen. Wartet, falls schon ein anderes
# Training läuft (GPU und RAM reichen nicht für zwei).
# Ergebnis: <arbeitsordner>/ergebnis-<profil>/<profil>.tflite (+ .json, Testprotokoll)
#
# Hinweis: Die Hintergrund-Daten (AudioSet, FMA, MIT-RIR) haben gemischte Lizenzen,
# das Modell ist nur für private, nicht-kommerzielle Nutzung gedacht.
set -euo pipefail

log() { printf '\n\033[1;36m==> %s\033[0m\n' "$*"; }
die() { printf '\n\033[1;31mFEHLER: %s\033[0m\n' "$*" >&2; exit 1; }

# ---------- Argumente ----------
PROFIL=""
DANACH="${WW_DANACH:-}" # Profile, die nach diesem noch drankommen
BIS=""
while [ $# -gt 0 ]; do
    case "$1" in
        --bis) BIS="${2:-}"; shift 2 ;;
        -*) die "Unbekannte Option $1" ;;
        *) if [ -z "$PROFIL" ]; then PROFIL="$1"; else DANACH="${DANACH:+$DANACH }$1"; fi; shift ;;
    esac
done
PROFIL="${PROFIL:-${WW_PROFIL:-stella}}"
BIS="${BIS:-${WW_BIS:-}}"
[ -z "$BIS" ] || [[ "$BIS" =~ ^[0-2]?[0-9]:[0-5][0-9]$ ]] || die "--bis braucht eine Uhrzeit wie 18:00"
for p in $DANACH; do
    case "$p" in stella|stella-stop) ;; *) die "Unbekanntes Profil '$p'" ;; esac
done

# Alltagssätze, bei denen keines der Wörter anspringen darf
ALLTAG=("300|de|Stella hat mich gestern angerufen" "300|de|Ich hab mit Stella geredet" "300|de|Das ist Stella"
        "300|de|Frag doch mal Stella" "300|de|Wie heißt die, Stella?" "300|de|Stella ist nicht da"
        "200|de|Hallo, wie geht es dir?" "200|de|Okay, alles klar" "200|de|Hey, was machst du da?"
        "200|de|Hallo zusammen" "200|de|Okay, dann bis später" "200|de|Hey, komm mal her"
        "200|de|An dieser Stelle" "200|de|Auf der Stelle" "200|de|Ich stelle das mal hier ab"
        "200|de|Mach mal die Musik leiser" "200|de|Mach das Licht aus" "200|en|Okay Google" "200|en|Alexa"
        "200|en|Hey Estelle" "200|en|Okay, tell her" "200|en|Hello, tell her" "200|en|Hey, sell it")

# ---------- Wort-Profile ----------
# Einträge: <anzahl>|<sprache en/de>|<text>. Englische und deutsche Stimmen, damit es beide
# Aussprachen kennt. Gegenbeispiele = ähnlich Klingendes, bei dem es NICHT anspringen soll.
case "$PROFIL" in
    stella)
        TITEL="Hey Stella / Okay Stella / Hallo Stella"
        POS=("5000|en|Hey Stella" "5000|en|Okay Stella" "3000|en|Hello Stella"
             "9000|de|Hey Stella" "9000|de|Okay Stella" "9000|de|Hallo Stella")
        OWN_POS=wecken
        # "Stella" allein ist Absicht ein Gegenbeispiel: Reden ÜBER Stella soll sie nicht wecken.
        NEG=("800|de|Stella" "800|en|Stella" "600|de|Hey Stelle" "600|de|Hey, stell das hin"
             "600|de|Okay, stell das ab" "600|de|Hallo Stelle" "500|de|stellen" "500|de|Estella"
             "500|de|Nutella" "500|en|Hey Bella" "500|en|Hey Ella" "500|de|Okay Bella"
             "500|de|Hallo Ella" "500|de|Hey Lena" "500|de|Hallo Lena" "500|de|Okay Lena"
             "400|de|Okay" "400|de|Hallo" "400|en|Hey" "400|en|Hey Siri" "400|de|Hey Sarah"
             "400|de|Hallo Steffi" "400|en|stellar" "400|de|Okay, Stefan"
             "600|de|Stella stopp" "600|de|Stopp Stella" "600|de|Stella aus" "400|de|Aus Stella"
             "${ALLTAG[@]}")
        ;;
    stella-stop)
        # Bricht sofort ab, was gerade läuft (Antwort, Musik, Wecker). "aus" nur mit deutschen
        # Stimmen, englische sprechen es falsch aus.
        TITEL="Stella stop / Stop Stella / Stella aus / Aus Stella"
        POS=("5000|en|Stella stop" "5000|en|Stop Stella" "8000|de|Stella stopp" "8000|de|Stopp Stella"
             "8000|de|Stella aus" "6000|de|Aus Stella")
        OWN_POS=stopp
        NEG=("800|de|Stella" "800|en|Stella" "800|de|stopp" "800|en|stop" "800|de|aus" "600|de|Hey Stella"
             "600|de|Okay Stella" "600|de|Hallo Stella" "500|de|Stoppuhr" "500|de|Stopp mal"
             "500|de|Stelle doch" "500|de|Stella, stell das" "500|de|Stall" "500|en|Stella, stay"
             "500|de|Stella, Stoff" "400|de|stoppen" "400|en|step" "400|de|Stopfen" "400|en|Stella Stock"
             "600|de|Stell das aus" "600|de|Stelle aus" "500|de|Licht aus" "500|de|ausstellen"
             "500|de|Stella, außer" "500|de|Stella aß" "500|de|Haus" "500|de|raus" "400|de|Stall aus"
             "400|de|Ausstellung" "400|en|Stella's house" "400|de|Maus"
             "${ALLTAG[@]}")
        ;;
    *) die "Unbekanntes Profil '$PROFIL' (verfügbar: stella, stella-stop)" ;;
esac

# Arbeitsordner: der alte Lucy-Ordner wird weiterbenutzt (Umgebungen und Daten sind schon da)
if [ -n "${WAKE_DIR:-}" ]; then W="$WAKE_DIR"
elif [ -d "$HOME/lucy-wakeword/venv-train" ]; then W="$HOME/lucy-wakeword"
else W="$HOME/wakeword"; fi
P="$PROFIL"
SESSION="ww-$P"
ERG="ergebnis-$P"
TRAIN_DIR="trained_models/$P"
DEFAULT_STEPS=40000

done_mark() { touch "$W/.done/$1"; }
is_done() { [ -f "$W/.done/$1" ]; }
SELF="$(readlink -f "$0")"
IS_WSL=""
grep -qi microsoft /proc/version 2>/dev/null && IS_WSL=1
# Eigene Aufnahmen: unter Windows direkt auf C:, damit man sie im Explorer reinlegen kann
REC="$W/aufnahmen"
[ -n "$IS_WSL" ] && [ -d /mnt/c ] && REC=/mnt/c/stella-aufnahmen
REC="${WW_AUFNAHMEN:-$REC}"

# ---------- Teil 1: Prüfungen (interaktiv), dann ab in tmux ----------
if [ -z "${WW_INNER:-}" ]; then
    log "Profil '$P': $TITEL"
    log "Prüfe GPU"
    command -v nvidia-smi >/dev/null || die "nvidia-smi fehlt. Unter WSL: aktuellen NVIDIA-Treiber in WINDOWS installieren (nicht in Ubuntu!)."
    nvidia-smi --query-gpu=name,memory.total --format=csv,noheader || die "GPU nicht erreichbar"

    # Bei der Validierung lädt microWakeWord mehrere GB auf einmal; mit den 12 GB, die WSL
    # standardmäßig bekommt (halber RAM), ist WSL am 03.12. komplett abgestürzt.
    MEM_GB=$(awk '/MemTotal/ {print int($2/1024/1024)}' /proc/meminfo)
    SWAP_GB=$(awk '/SwapTotal/ {print int($2/1024/1024)}' /proc/meminfo)
    log "Arbeitsspeicher in Linux: ${MEM_GB} GB RAM + ${SWAP_GB} GB Swap"
    if [ $(( MEM_GB + SWAP_GB )) -lt 22 ]; then
        if [ -n "$IS_WSL" ]; then
            die "Zu wenig Speicher für WSL (${MEM_GB}+${SWAP_GB} GB, nötig ca. 22 GB). In PowerShell:
  \"[wsl2]\`nmemory=19GB\`nswap=8GB\" | Set-Content -Encoding ascii \$env:USERPROFILE\\.wslconfig; wsl --shutdown
und dann neu starten. (Werte für 24 GB RAM; bei mehr RAM gern mehr.)"
        fi
        die "Zu wenig Arbeitsspeicher (${MEM_GB}+${SWAP_GB} GB, nötig ca. 22 GB)."
    fi

    mkdir -p "$W/.done"
    touch "$W/.schreibtest" 2>/dev/null && rm -f "$W/.schreibtest" || \
        die "Linux-Dateisystem ist schreibgeschützt. In PowerShell 'wsl --shutdown' ausführen und neu starten (oft ist C: voll)."
    FREE_GB=$(df -BG --output=avail "$W" | tail -1 | tr -dc '0-9')
    if [ -n "$IS_WSL" ] && [ -d /mnt/c ]; then
        # Ubuntu liegt in einer Datei auf C:. Ist C: voll, wird Linux plötzlich schreibgeschützt.
        WIN_GB=$(df -BG --output=avail /mnt/c | tail -1 | tr -dc '0-9')
        [ "$WIN_GB" -lt "$FREE_GB" ] && FREE_GB=$WIN_GB
    fi
    NEED_GB=12
    is_done negative_sets || NEED_GB=50
    [ "$FREE_GB" -ge "$NEED_GB" ] || die "Nur ${FREE_GB} GB frei (auf C: bzw. in Linux), gebraucht werden ca. ${NEED_GB} GB."

    mkdir -p "$REC"/{wecken,stopp,anderes} 2>/dev/null || true
    N_REC=$(find "$REC" -type f 2>/dev/null | wc -l)
    log "Eigene Aufnahmen: $N_REC Dateien in $REC"

    if ! command -v tmux >/dev/null || ! command -v ffmpeg >/dev/null || ! command -v wget >/dev/null; then
        log "Installiere System-Pakete"
        sudo apt-get update -qq
        sudo apt-get install -y -qq git wget curl unzip ffmpeg libsndfile1 build-essential tmux
    fi
    if ! command -v uv >/dev/null && [ ! -x "$HOME/.local/bin/uv" ]; then
        log "Installiere uv"
        curl -LsSf https://astral.sh/uv/install.sh | sh
    fi

    # Neue Datei + mv statt Überschreiben: ein laufendes Training liest sein Skript noch.
    SCRIPT="$W/train-$P.sh"
    if [ "$SELF" != "$SCRIPT" ]; then
        cp "$SELF" "$SCRIPT.neu" && mv -f "$SCRIPT.neu" "$SCRIPT"
    fi
    log "Starte Training in tmux-Sitzung '$SESSION' (wieder ansehen: tmux attach -t $SESSION)"
    tmux kill-session -t "$SESSION" 2>/dev/null || true
    tmux new-session -d -s "$SESSION" \
        "WW_INNER=1 WW_PROFIL='$P' WW_DANACH='$DANACH' WW_BIS='$BIS' WW_AUFNAHMEN='$REC' WAKE_DIR='$W' bash '$SCRIPT' 2>&1 | tee -a '$W/training-$P.log'; echo; echo 'Fertig. Enter zum Schliessen.'; read"
    exec tmux attach -t "$SESSION"
fi

# ---------- Teil 2: das eigentliche Training (läuft in tmux) ----------
export PATH="$HOME/.local/bin:$PATH"
cd "$W"
mkdir -p .done
NPROC="$(nproc)"

# Installiert Pakete in eine venv. Schlägt es fehl (z. B. kaputte Datei im uv-Cache nach vollem
# Laufwerk), wird der Cache geleert und einmal neu geladen.
uvi() {
    local venv="$1"; shift
    VIRTUAL_ENV="$venv" uv pip install "$@" && return 0
    log "Installation fehlgeschlagen, leere uv-Cache und lade neu"
    uv cache clean
    VIRTUAL_ENV="$venv" uv pip install --refresh "$@"
}

# Download erst in eine .part-Datei, fertig dann umbenennen: so gilt ein abgebrochener Download nie als
# fertig. Hängt die Verbindung, bricht wget nach 60 s ab und setzt fort (bis zu 20 Versuche).
dl() { # dl <ziel> <url>
    wget --progress=dot:giga --timeout=60 --tries=20 --waitretry=5 -c -O "$1.part" "$2" && mv -f "$1.part" "$1"
}

# --- Umgebungen: zwei getrennte venvs, damit torch und TensorFlow sich nicht die CUDA-Pakete zerschiessen
if ! is_done venv_piper; then
    log "Python-Umgebung für Piper (Sprachbeispiele)"
    uv venv -q --clear --python 3.10 venv-piper
    uvi "$W/venv-piper" "piper-sample-generator>=3.2" torch torchaudio
    done_mark venv_piper
fi

if ! is_done venv_train; then
    log "Python-Umgebung für das Training (TensorFlow + microWakeWord)"
    [ -d microWakeWord ] || git clone -q https://github.com/kahrendt/microWakeWord
    uv venv -q --clear --python 3.10 venv-train
    uvi "$W/venv-train" \
        "git+https://github.com/whatsnowplaying/audio-metadata@d4ebb238e6a401bb1a5aaaac60c9e2b3cb30929f" \
        -e ./microWakeWord "tensorflow[and-cuda]" "datasets[audio]<4" scipy tqdm pyyaml tensorboard
    done_mark venv_train
fi

PY_PIPER="$W/venv-piper/bin/python"
PY_TRAIN="$W/venv-train/bin/python"

# microWakeWord schreibt Trainingskurven per tf.summary, das braucht TensorBoard
"$PY_TRAIN" -c "import tensorboard" 2>/dev/null || uvi "$W/venv-train" tensorboard

log "Prüfe, ob TensorFlow die GPU sieht"
"$PY_TRAIN" -c "import tensorflow as tf, sys; g=tf.config.list_physical_devices('GPU'); print(g); sys.exit(0 if g else 1)" \
    2>/dev/null || die "TensorFlow findet keine GPU. Auf der CPU würde das Training Tage dauern."

# --- Piper-Stimmen: Das .pt-Modell braucht das Modul piper_train und seine .pt.json, beides nur im Git-Repo
[ -d piper-sample-generator/piper_train ] || { rm -rf piper-sample-generator; git clone -q https://github.com/rhasspy/piper-sample-generator; }
PIPER_MODEL="piper-sample-generator/models/en_US-libritts_r-medium.pt"
PIPER_MODEL_DE="piper-sample-generator/models/de_DE-mls-medium.pt"
[ -s models/en_US-libritts_r-medium.pt ] && [ ! -s "$PIPER_MODEL" ] && mv models/en_US-libritts_r-medium.pt "$PIPER_MODEL"
for m in "$PIPER_MODEL" "$PIPER_MODEL_DE"; do
    # Reste abgebrochener Downloads (älterer Skriptstand) sind kleiner als 150 MB: weg damit
    if [ -f "$m" ] && [ "$(stat -c %s "$m")" -lt 150000000 ]; then rm -f "$m"; fi
    [ -s "$m" ] || dl "$m" "https://github.com/rhasspy/piper-sample-generator/releases/download/v2.0.0/$(basename "$m")"
done

# --- Nicht zwei Trainings gleichzeitig: GPU-Speicher und RAM reichen nicht
if pgrep -f microwakeword.model_train_eval >/dev/null; then
    log "Warte, bis das laufende andere Training fertig ist"
    while pgrep -f microwakeword.model_train_eval >/dev/null; do sleep 60; done
    sleep 60
fi

# --- Zwischendaten des aufgegebenen Lucy-Wake-Words löschen (Platz auf C:); Lucy-Ergebnisse bleiben
OLD=$(ls -d positive_samples* adversarial_samples* positive_features* adversarial_features* tmp_gen 2>/dev/null || true)
if [ -n "$OLD" ]; then
    log "Lösche alte Lucy-Zwischendaten: $(echo $OLD)"
    rm -rf $OLD
    rm -f .done/positives* .done/negatives_tts* .done/features_pos* .done/features_neg* .nacht_scale
fi

# --- Sprachbeispiele erzeugen
gen() { # gen <text> <anzahl> <zielordner> <en|de>
    local text="$1" n="$2" out="$3" lang="$4" tmp model speakers bs tag
    if [ "$lang" = de ]; then
        model="$PIPER_MODEL_DE"; speakers=230 # deutsches MLS-Modell hat nur 236 Sprecher
    else
        model="$PIPER_MODEL"; speakers=500
    fi
    tmp="$W/tmp_gen"
    # Bei vollem GPU-Speicher (das deutsche Modell braucht mehr) mit kleineren Paketen nochmal
    for bs in 50 16 4; do
        rm -rf "$tmp"
        PYTHONPATH="$W/piper-sample-generator" PYTORCH_CUDA_ALLOC_CONF=expandable_segments:True \
            "$PY_PIPER" -m piper_sample_generator "$text" --model "$model" \
            --max-samples "$n" --batch-size "$bs" --max-speakers "$speakers" --output-dir "$tmp" && break
        [ "$bs" = 4 ] && die "Sprachbeispiele für '$text' liessen sich nicht erzeugen"
        log "Erzeugung fehlgeschlagen, versuche mit kleineren Paketen"
    done
    tag="${lang}_$(echo "$text" | tr -c 'a-zA-Z0-9' '_')"
    mkdir -p "$out"
    for f in "$tmp"/*.wav; do mv "$f" "$out/${tag}_$(basename "$f")"; done
    rm -rf "$tmp"
}

gen_list() { # gen_list <zielordner> <anzahl|sprache|text>...
    local out="$1" e n lang text; shift
    rm -rf "$out"
    for e in "$@"; do
        n="${e%%|*}"; e="${e#*|}"; lang="${e%%|*}"; text="${e#*|}"
        log "  $n× '$text' ($lang)"
        gen "$text" "$n" "$out" "$lang"
    done
}

mkdir -p "$P"
if ! is_done "${P}_pos"; then
    log "Erzeuge Beispiele für: $TITEL"
    gen_list "$P/pos_samples" "${POS[@]}"
    done_mark "${P}_pos"
fi
if ! is_done "${P}_neg"; then
    log "Erzeuge ähnlich klingende Gegenbeispiele"
    gen_list "$P/neg_samples" "${NEG[@]}"
    done_mark "${P}_neg"
fi

# --- Hintergrund-Geräusche und Raumhall (für alle Profile gemeinsam)
to16k() { # to16k <quellordner> <zielordner> <muster>
    mkdir -p "$2"
    find "$1" -type f -name "$3" -print0 | \
        xargs -0 -P "$NPROC" -I{} sh -c 'ffmpeg -nostdin -loglevel error -y -i "$1" -ar 16000 -ac 1 -sample_fmt s16 "$2/$(basename "${1%.*}").wav" || true' _ {} "$2"
}

if ! is_done rirs; then
    log "Lade Raumhall-Daten (MIT RIR)"
    rm -rf mit_rirs && mkdir -p mit_rirs
    "$PY_TRAIN" - <<'EOF'
import os, datasets, numpy as np, scipy.io.wavfile
from tqdm import tqdm
ds = datasets.load_dataset("davidscripka/MIT_environmental_impulse_responses", split="train", streaming=True)
for row in tqdm(ds):
    name = row["audio"]["path"].split("/")[-1]
    scipy.io.wavfile.write(os.path.join("mit_rirs", name), 16000, (row["audio"]["array"] * 32767).astype(np.int16))
EOF
    done_mark rirs
fi

if ! is_done audioset; then
    log "Lade Hintergrund-Geräusche (AudioSet)"
    mkdir -p audioset/raw
    for part in 00 01 02; do
        [ -s "audioset/$part.parquet" ] || dl "audioset/$part.parquet" \
            "https://huggingface.co/datasets/agkphysics/AudioSet/resolve/main/data/bal_train/$part.parquet"
    done
    # Audio liegt als Bytes in den Parquet-Dateien; rausschreiben, dann mit ffmpeg auf 16 kHz
    "$PY_TRAIN" - <<'EOF'
import glob, os, pyarrow.parquet as pq
n = 0
for p in sorted(glob.glob("audioset/*.parquet")):
    t = pq.read_table(p, columns=["video_id", "audio"])
    for vid, a in zip(t.column("video_id").to_pylist(), t.column("audio").to_pylist()):
        if a and a.get("bytes"):
            ext = os.path.splitext(a.get("path") or "")[1] or ".flac"
            with open(os.path.join("audioset/raw", vid + ext), "wb") as f:
                f.write(a["bytes"])
            n += 1
print(n, "AudioSet-Clips")
EOF
    to16k audioset/raw audioset_16k '*'
    done_mark audioset
fi

if ! is_done fma; then
    log "Lade Musik (Free Music Archive)"
    mkdir -p fma
    [ -s fma/fma_xs.zip ] || dl fma/fma_xs.zip \
        https://huggingface.co/datasets/mchl914/fma_xsmall/resolve/main/fma_xs.zip
    unzip -q -o fma/fma_xs.zip -d fma
    to16k fma fma_16k '*.mp3'
    done_mark fma
fi

if ! is_done negative_sets; then
    log "Lade fertige Negativ-Daten (Sprache, Partygeräusche, Stille) – dauert"
    mkdir -p negative_datasets
    for f in dinner_party dinner_party_eval no_speech speech; do
        [ -s "negative_datasets/$f.zip" ] || dl "negative_datasets/$f.zip" \
            "https://huggingface.co/datasets/kahrendt/microwakeword/resolve/main/$f.zip"
        unzip -q -o "negative_datasets/$f.zip" -d negative_datasets
        rm -f "negative_datasets/$f.zip"
    done
    done_mark negative_sets
fi

if ! is_done speech_de; then
    log "Lade deutsche Sprache (28 Stunden Hörbücher) als Gegenbeispiele"
    mkdir -p speech_de/train speech_de/test
    for part in dev test; do
        dl "speech_de/$part.parquet" \
            "https://huggingface.co/datasets/facebook/multilingual_librispeech/resolve/main/german/$part-00000-of-00001.parquet"
    done
    "$PY_TRAIN" - <<'EOF'
import pyarrow.parquet as pq
for part, out in (("dev", "train"), ("test", "test")):
    i = 0
    for batch in pq.ParquetFile(f"speech_de/{part}.parquet").iter_batches(100, columns=["audio"]):
        for a in batch.column("audio").to_pylist():
            with open(f"speech_de/{out}/{i:05d}.audio", "wb") as f:
                f.write(a["bytes"])
            i += 1
    print(i, "Aufnahmen", part)
EOF
    rm -f speech_de/*.parquet
    done_mark speech_de
fi

if ! is_done far_rirs; then
    log "Simuliere Räume mit Sprecher am anderen Ende (1,5 bis 7 m Abstand)"
    "$PY_TRAIN" -c "import pyroomacoustics" 2>/dev/null || uvi "$W/venv-train" pyroomacoustics
    rm -rf far_rirs && mkdir -p far_rirs
    "$PY_TRAIN" - <<'EOF'
import numpy as np, pyroomacoustics as pra, scipy.io.wavfile
rng = np.random.default_rng(1)
n = 0
while n < 1500:
    dim = rng.uniform([2.5, 2.5, 2.2], [7.5, 6.0, 3.0])
    try:
        absorption, order = pra.inverse_sabine(rng.uniform(0.2, 0.8), dim)
    except ValueError:
        continue  # Nachhallzeit in diesem Raum nicht möglich
    room = pra.ShoeBox(dim, fs=16000, materials=pra.Material(absorption), max_order=min(order, 17), air_absorption=True)
    mic = np.array([rng.uniform(0.2, dim[0] - 0.2), rng.uniform(0.2, dim[1] - 0.2), rng.uniform(0.4, 1.6)])
    k = 0
    for _ in range(30):
        src = np.array([rng.uniform(0.3, dim[0] - 0.3), rng.uniform(0.3, dim[1] - 0.3), rng.uniform(0.9, 1.8)])
        if 1.5 <= np.linalg.norm(src - mic) <= 7 and k < 5:
            room.add_source(src)
            k += 1
    if not k:
        continue
    room.add_microphone(mic)
    room.compute_rir()
    for rir in room.rir[0]:
        # Laufzeit vorne abschneiden, sonst rutscht das Wort nach hinten aus dem Fenster
        start = max(0, int(np.argmax(np.abs(rir) > 0.3 * np.abs(rir).max())) - 8)
        rir = rir[start:start + 16000]
        scipy.io.wavfile.write(f"far_rirs/{n:04d}.wav", 16000, (rir / np.abs(rir).max() * 0.95).astype(np.float32))
        n += 1
print(n, "Raum-Positionen")
EOF
    done_mark far_rirs
fi

# --- Eigene Aufnahmen: lange Dateien an den Pausen in einzelne Rufe schneiden
OWN_HASH=$(find "$REC" -type f -printf '%P %s\n' 2>/dev/null | sort | md5sum | cut -c1-12)
if [ "$(cat "$P/own.hash" 2>/dev/null)" != "$OWN_HASH" ]; then
    log "Schneide eigene Aufnahmen aus $REC"
    rm -rf "$P/own_raw" "$P/own" "$P/own_pos_features" "$P/own_neg_features"
    for d in wecken stopp anderes; do
        mkdir -p "$P/own_raw/$d"
        i=0
        while IFS= read -r -d '' f; do
            i=$((i + 1))
            ffmpeg -nostdin -loglevel error -y -i "$f" -ar 16000 -ac 1 -sample_fmt s16 "$P/own_raw/$d/$i.wav" \
                || { echo "  nicht lesbar, übersprungen: $f"; rm -f "$P/own_raw/$d/$i.wav"; }
        done < <(find "$REC/$d" -type f -print0 2>/dev/null | sort -z)
    done
    "$PY_TRAIN" - "$P" "$OWN_POS" <<'EOF'
import glob, os, sys
import numpy as np, scipy.io.wavfile as wav
p, pos = sys.argv[1:]
FR = 320  # 20 ms
def phrases(x):
    """Rufe finden: lauter als das Grundrauschen, Lücken bis 0,4 s gehören noch zum selben Ruf."""
    n = len(x) // FR
    if n < 25:
        return []
    db = 10 * np.log10(np.mean(x[:n * FR].astype(np.float64).reshape(n, FR) ** 2, axis=1) + 1)
    db = np.convolve(np.pad(db, 1, mode="edge"), np.ones(3) / 3, "valid")
    # Rauschen gleitend messen (10 s), falls es im Raum mal lauter wird
    noise = np.array([np.percentile(db[max(0, i - 250):i + 250], 20) for i in range(n)])
    idx = np.flatnonzero(db > noise + 7)
    if not len(idx):
        return []
    groups = np.split(idx, np.flatnonzero(np.diff(idx) > 20) + 1)
    # Leises Rascheln fällt raus, Rufe vom anderen Raumende liegen noch gut 20 dB über dem Rauschen
    return [(g[0] * FR, (g[-1] + 1) * FR) for g in groups if db[g].max() >= noise[g[0]] + 16]
for d in ("wecken", "stopp", "anderes"):
    ok = weg = 0
    for f in sorted(glob.glob(f"{p}/own_raw/{d}/*.wav")):
        x = wav.read(f)[1]
        name = os.path.basename(f)[:-4]
        if d == "anderes":  # normales Reden, in 3-s-Stücken
            for i in range(0, len(x), 48000):
                if len(x) - i >= 32000:
                    os.makedirs(f"{p}/own/neg", exist_ok=True)
                    wav.write(f"{p}/own/neg/anderes_{name}_{i}.wav", 16000, x[i:i + 48000]); ok += 1
            continue
        for a, b in phrases(x):
            if not 0.7 <= (b - a) / 16000 <= 2.4:  # kürzer = nur ein halber Ruf
                weg += 1
                continue
            ok += 1
            # Jeder fünfte Ruf wird nie trainiert, sondern ist die Prüfung am Ende (mit 1 s Vorlauf)
            test = d == pos and ok % 5 == 0
            out = f"{p}/own/" + ("test" if test else "pos" if d == pos else "neg")
            os.makedirs(out, exist_ok=True)
            a0 = max(0, a - (16000 if test else 1600))
            b0 = min(len(x), b + (8000 if test else 800))
            wav.write(f"{out}/{d}_{name}_{a}.wav", 16000, x[a0:b0])
    print(f"  {d}: {ok} Stücke übernommen, {weg} verworfen (zu kurz oder zu lang)")
EOF
    rm -rf "$P/own_raw"
    if [ -d "$TRAIN_DIR" ]; then
        log "Aufnahmen haben sich geändert: Training beginnt von vorn (altes Ergebnis in $ERG bleibt)"
        rm -rf "$TRAIN_DIR"
    fi
    rm -f ".done/${P}_train"
    echo "$OWN_HASH" > "$P/own.hash"
fi

# --- Spektrogramme berechnen: erst Hall vom anderen Raumende, dann Geräusche, dann Lautstärke.
# So klingt ein normal gesprochener Ruf aus der Entfernung: leise, hallig, mit Geräuschen davor.
cat > ww_features.py <<'EOF'
import os, sys
os.environ["CUDA_VISIBLE_DEVICES"] = ""
os.environ["TF_CPP_MIN_LOG_LEVEL"] = "3"
import glob, random, shutil, warnings
from multiprocessing import Pool
import numpy as np

KEEP = 260  # 2,6 s reichen: Trainingsfenster (ca. 2,1 s) plus Verschiebung

def load(path):
    import soundfile as sf, soxr
    x, sr = sf.read(path, dtype="float32", always_2d=True)
    x = x[:, 0]
    return x if sr == 16000 else soxr.resample(x, sr, 16000).astype(np.float32)

def job(a):
    files, out, rep, kind, seed = a
    if not files:
        return 0
    warnings.simplefilter("ignore")
    random.seed(seed); np.random.seed(seed)
    import audiomentations as am
    from mmap_ninja.ragged import RaggedMmap
    from microwakeword.audio.audio_utils import generate_features_for_clip
    aug = am.Compose([
        am.SevenBandParametricEQ(p=0.2, min_gain_db=-6, max_gain_db=6),
        am.PitchShift(p=0.1, min_semitones=-2, max_semitones=2),
        am.OneOf([am.ApplyImpulseResponse(ir_path="far_rirs", p=1.0),
                  am.ApplyImpulseResponse(ir_path="far_rirs", p=1.0),
                  am.ApplyImpulseResponse(ir_path="mit_rirs", p=1.0)], p=0.3 if kind == "own" else 0.8),
        am.TanhDistortion(p=0.05, min_distortion=0.0001, max_distortion=0.1),
        am.AddColorNoise(p=0.25, min_snr_db=5, max_snr_db=30),
        am.AddBackgroundNoise(sounds_path=["fma_16k", "audioset_16k"], p=0.75, min_snr_db=-5, max_snr_db=15),
        am.Gain(p=1.0, min_gain_db=-40, max_gain_db=0),
        am.Normalize(apply_to="only_too_loud_sounds", p=1.0),
    ])
    def gen():
        for _ in range(rep):
            for f in files:
                try:
                    x = load(f)
                except Exception as e:
                    print("übersprungen:", f, e, flush=True)
                    continue
                if len(x) < 1600:
                    continue
                if kind not in ("speech", "raw"):  # Wort ans Ende, 0,2 s Nachlauf
                    x = np.pad(x, (0, random.randint(3120, 3280)))[-51200:]
                    x = np.pad(x, (51200 - len(x), 0))
                if kind != "raw":
                    x = aug(samples=x, sample_rate=16000)
                s = generate_features_for_clip(x, 10)
                if kind not in ("speech", "raw"):
                    s = s[-KEEP:]
                # Werte sind ganzzahlig * 0,0390625; als uint16 halb so gross, microWakeWord rechnet zurück
                yield np.clip(np.rint(s / 0.0390625), 0, 65535).astype(np.uint16)
    RaggedMmap.from_generator(out_dir=out, sample_generator=gen(), batch_size=100, verbose=False)
    return len(files) * rep

if __name__ == "__main__":
    src, dst, rep, kind = sys.argv[1], sys.argv[2], int(sys.argv[3]), sys.argv[4]
    # kind: wort (train/validation/testing), own (nur Training), speech (lange Sprache, nur Training),
    #       raw (lange Sprache unverändert, zum Zählen von Fehlauslösern)
    files = sorted(glob.glob(os.path.join(src, "*")))
    random.Random(10).shuffle(files)
    shutil.rmtree(dst, ignore_errors=True)
    if kind == "wort":
        # Prüfmenge klein halten: sie wird bei jeder Zwischenprüfung komplett in den RAM geladen
        k = min(1500, len(files) // 10)
        sets = [("validation", files[:k], 1), ("testing", files[k:2 * k], 1), ("training", files[2 * k:], rep)]
    elif kind == "raw":
        sets = [("validation_ambient", files[:250], 1), ("testing_ambient", files[250:], 1)]
    else:
        sets = [("training", files, rep)]
    ram_gb = int(next(l for l in open("/proc/meminfo") if l.startswith("MemAvailable")).split()[1]) / 1e6
    procs = max(1, min(os.cpu_count(), int(ram_gb / 1.5)))
    jobs = []
    for name, fs, r in sets:
        os.makedirs(os.path.join(dst, name))
        shards = max(1, min(procs * 4, len(fs) // 20))
        for i in range(shards):
            jobs.append((fs[i::shards], os.path.join(dst, name, f"s{i}_mmap"), r, kind, len(jobs)))
    total = 0
    with Pool(procs, maxtasksperchild=4) as pool:
        for i, n in enumerate(pool.imap_unordered(job, jobs), 1):
            total += n
            print(f"  {i}/{len(jobs)} Pakete, {total} Beispiele", flush=True)
EOF

features() { # features <done-marke> <quelle> <ziel> <wiederholungen> <art>
    is_done "$1" && return 0
    log "Berechne Merkmale: $3 (CPU, dauert)"
    "$PY_TRAIN" ww_features.py "$2" "$3" "$4" "$5"
    done_mark "$1"
}
features "${P}_feat_pos" "$P/pos_samples" "$P/pos_features" 3 wort
features "${P}_feat_neg" "$P/neg_samples" "$P/neg_features" 2 wort
# Die Tonbeispiele selbst braucht danach niemand mehr, Platz auf C: ist knapp
rm -rf "$P/pos_samples" "$P/neg_samples"
features speech_de_feat speech_de/train speech_de_features 2 speech
features speech_de_eval speech_de/test speech_de_eval 1 raw
for k in pos neg; do
    if [ -d "$P/own/$k" ] && [ ! -f "$P/own_${k}_features/fertig" ]; then
        log "Berechne Merkmale deiner eigenen Aufnahmen ($k)"
        "$PY_TRAIN" ww_features.py "$P/own/$k" "$P/own_${k}_features" 40 own
        touch "$P/own_${k}_features/fertig"
    fi
done

# --- Schrittzahl: fest, oder mit --bis passend zur Uhrzeit (minus 45 min Test/Export und 1 h Puffer).
# Zwei Phasen: erst grob, dann feiner (kleinere Lernrate).
STEPS=$DEFAULT_STEPS
if [ -n "$BIS" ]; then
    STEPS=$("$PY_TRAIN" - "$BIS" "$(echo $DANACH | wc -w)" <<'EOF'
import datetime as dt, sys
now = dt.datetime.now()
h, m = map(int, sys.argv[1].split(":"))
end = now.replace(hour=h, minute=m, second=0, microsecond=0)
if end <= now:
    end += dt.timedelta(days=1)
# RTX 3070 unter WSL: ca. 0,57 s pro Schritt reines Training, dazu die Validierung alle 500 Schritte
per_step = 0.8
rest = int(sys.argv[2])  # weitere Wörter danach: Zeit teilen, je 2 h für deren Vorbereitung
budget = ((end - now).total_seconds() - rest * 7200) / (rest + 1) - 45 * 60 - 60 * 60
steps = max(10000, min(150000, int(budget / per_step) // 1000 * 1000))
print(f"Budget {budget/3600:.1f} h -> {steps} Schritte", file=sys.stderr)
print(steps)
EOF
)
fi
S1=$(( STEPS * 3 / 4 / 1000 * 1000 )); S2=$(( STEPS - S1 ))

log "Schreibe Trainings-Einstellungen (Schritte: $S1 + $S2)"
"$PY_TRAIN" - "$S1,$S2" "$P" "$TRAIN_DIR" <<'EOF'
import os, sys, yaml
steps = [int(x) for x in sys.argv[1].split(",")]
p, train_dir = sys.argv[2], sys.argv[3]
k = len(steps)
def feat(d, w, truth, trunc):
    return {"features_dir": d, "sampling_weight": w, "penalty_weight": 1.0,
            "truth": truth, "truncation_strategy": trunc, "type": "mmap",
            # Das Wort beim Training um 0–90 ms verschieben, wie es am Board auch ankommt
            "fixed_right_cutoffs": list(range(10)) if trunc == "fixed_right_cutoff" else [0]}
config = {
    "window_step_ms": 10,
    "train_dir": train_dir,
    "features": [
        feat(f"{p}/pos_features", 2.0, True, "fixed_right_cutoff"),
        feat(f"{p}/neg_features", 5.0, False, "fixed_right_cutoff"),
        feat("speech_de_features", 8.0, False, "random"),
        feat("speech_de_eval", 0.0, False, "split"),
        feat("negative_datasets/speech", 10.0, False, "random"),
        feat("negative_datasets/dinner_party", 10.0, False, "random"),
        feat("negative_datasets/no_speech", 5.0, False, "random"),
        feat("negative_datasets/dinner_party_eval", 0.0, False, "split"),
    ],
    # alle Listen pro Phase gleich lang
    "training_steps": steps,
    "positive_class_weight": [1] * k,
    "negative_class_weight": [20] * k,
    "learning_rates": [0.001, 0.0001][:k],
    "batch_size": 128,
    "time_mask_max_size": [0] * k, "time_mask_count": [0] * k,
    "freq_mask_max_size": [0] * k, "freq_mask_count": [0] * k,
    "eval_step_interval": 500,
    "clip_duration_ms": 1500,
    # Erst: höchstens 0,5 Fehlauslöser pro Stunde (Partygeräusche), dann maximale Trefferquote
    "target_minimization": 0.5,
    "minimization_metric": "ambient_false_positives_per_hour",
    "maximization_metric": "average_viable_recall",
}
for d, w, truth in ((f"{p}/own_pos_features", 1.0, True), (f"{p}/own_neg_features", 2.0, False)):
    if os.path.isdir(d):
        config["features"].append(feat(d, w, truth, "fixed_right_cutoff"))
with open(f"{p}/training_parameters.yaml", "w") as f:
    yaml.dump(config, f)
EOF

if ! is_done "${P}_train"; then
log "Training (RTX 3070: grob 0,6–0,8 s pro Schritt)"
"$PY_TRAIN" -m microwakeword.model_train_eval \
    --training_config="$P/training_parameters.yaml" \
    --train 1 \
    --restore_checkpoint 1 \
    --test_tf_nonstreaming 0 \
    --test_tflite_nonstreaming 0 \
    --test_tflite_nonstreaming_quantized 0 \
    --test_tflite_streaming 0 \
    --test_tflite_streaming_quantized 1 \
    --use_weights "best_weights" \
    mixednet \
    --pointwise_filters "64,64,64,64" \
    --repeat_in_block "1, 1, 1, 1" \
    --mixconv_kernel_sizes '[5], [7,11], [9,15], [23]' \
    --residual_connection "0,0,0,0" \
    --first_conv_filters 32 \
    --first_conv_kernel_size 5 \
    --stride 3 2>&1 | tee "$P/train_eval.log"
done_mark "${P}_train"
fi

# --- Ergebnis einsammeln
MODEL="$TRAIN_DIR/tflite_stream_state_internal_quant/stream_state_internal_quant.tflite"
[ -s "$MODEL" ] || die "Kein Modell entstanden, siehe $W/$P/train_eval.log"
mkdir -p "$ERG"
cp "$MODEL" "$ERG/$P.tflite"
cp "$P/train_eval.log" "$ERG/train_eval.log"
cp "$P/training_parameters.yaml" "$ERG/"
cat > "$ERG/$P.json" <<EOF
{
  "type": "micro",
  "wake_word": "${TITEL}",
  "author": "L8teNever",
  "model": "$P.tflite",
  "trained_languages": ["en", "de"],
  "version": 2,
  "micro": {
    "probability_cutoff": 0.97,
    "sliding_window_size": 5,
    "feature_step_size": 10,
    "tensor_arena_size": 30000,
    "minimum_esphome_version": "2024.7.0"
  }
}
EOF
if [ -d "$P/own/test" ]; then
    log "Prüfe mit deinen eigenen Rufen (die nicht im Training waren)"
    "$PY_TRAIN" - "$ERG/$P.tflite" "$P/own/test" <<'EOF' | tee "$ERG/eigene-stimme.txt"
import glob, os, sys
os.environ["CUDA_VISIBLE_DEVICES"] = ""
import numpy as np, scipy.io.wavfile as wav
from microwakeword.inference import Model
files = sorted(glob.glob(sys.argv[2] + "/*.wav"))
best = []
for f in files:
    # neues Modell pro Datei, damit nichts vom vorigen Ruf im Speicher bleibt
    pr = Model(sys.argv[1]).predict_clip(wav.read(f)[1], step_ms=10)
    best.append(np.convolve(pr, np.ones(5) / 5, "valid").max())
for c in (0.5, 0.7, 0.8, 0.9, 0.95, 0.97):
    print(f"Schwelle {c:.2f}: {sum(b >= c for b in best)} von {len(best)} Rufen erkannt")
EOF
fi
cat > "$ERG/LIES-MICH.txt" <<EOF
${TITEL} (microWakeWord), trainiert $(date '+%d.%m.%Y %H:%M').
probability_cutoff in $P.json ist ein Startwert. Die Testergebnisse am Ende von
train_eval.log zeigen Trefferquote und Fehlauslöser je Schwelle, danach anpassen.
Nur für private, nicht-kommerzielle Nutzung (Lizenzen der Trainingsdaten).
EOF

log "FERTIG: $W/$ERG/$P.tflite"
if [ -n "$IS_WSL" ]; then
    echo "Im Windows-Explorer: \\\\wsl\$\\Ubuntu${W}/$ERG"
fi
if [ -n "$DANACH" ]; then
    log "Weiter mit: $DANACH"
    NEXT="${DANACH%% *}"; REST="${DANACH#"$NEXT"}"
    WW_PROFIL="$NEXT" WW_DANACH="${REST# }" exec bash "$0"
fi
