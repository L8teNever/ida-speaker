#!/usr/bin/env bash
# Trainiert ein eigenes Wake-Word ("Lucy") mit microWakeWord auf einer NVIDIA-GPU.
# Läuft unter Linux oder WSL2 (Ubuntu). Unter Windows: train-windows.ps1 starten.
#
#   curl -fsSL https://raw.githubusercontent.com/L8teNever/ida-speaker/main/tools/wakeword/train.sh -o ~/train-lucy.sh && bash ~/train-lucy.sh
#
# Läuft in tmux weiter, auch wenn das Fenster zugeht (wieder ansehen: tmux attach -t lucy).
# Bricht es ab, einfach nochmal starten: fertige Schritte werden übersprungen.
# Ergebnis: ~/lucy-wakeword/ergebnis/lucy.tflite (+ lucy.json, training.log)
#
# Nachtmodus:  bash ~/train-lucy.sh --nacht
#   Größeres Training (englische + deutsche Stimmen, mehr Gegenbeispiele, mehr Schritte) in einer
#   eigenen tmux-Sitzung "lucy-nacht". Wartet, bis ein laufendes normales Training fertig ist, und
#   rechnet die Schrittzahl so aus, dass es bis NACHT_BIS (Standard 08:00) mit Puffer fertig ist.
#   Ergebnis: ~/lucy-wakeword/ergebnis-nacht/. Das Ergebnis des normalen Laufs bleibt erhalten.
#
# Hinweis: Die Hintergrund-Daten (AudioSet, FMA, MIT-RIR) haben gemischte Lizenzen,
# das Modell ist nur für private, nicht-kommerzielle Nutzung gedacht.
set -euo pipefail

WORD="${WAKE_WORD:-Lucy}"
NAME="$(echo "$WORD" | tr '[:upper:]' '[:lower:]')"
W="${WAKE_DIR:-$HOME/${NAME}-wakeword}"
POS_SAMPLES="${POS_SAMPLES:-10000}"
TRAIN_STEPS="${TRAIN_STEPS:-25000}"
# Schreibweisen fürs Englisch-TTS (Piper); verschiedene Varianten = verschiedene Aussprachen
POS_TEXTS=("Lucy" "Luci" "loo_see")
# Ähnlich klingende Wörter, bei denen es NICHT anspringen soll
NEG_TEXTS=("Lucky" "Lucia" "Luzie" "juicy" "loose" "Lust" "Lucas" "lose it" "Bruce" "Lou" "Susi" "lucid" "loosely" "Lizzy" "Lisa")

NACHT=""
[ "${1:-}" = "--nacht" ] && NACHT=1
[ -n "${LUCY_NACHT:-}" ] && NACHT=1
NACHT_BIS="${NACHT_BIS:-08:00}"
if [ -n "$NACHT" ]; then
    SUF="_nacht"; SESSION="${NAME}-nacht"; ERG="ergebnis-nacht"; TRAIN_DIR="trained_models/nacht"
else
    SUF=""; SESSION="$NAME"; ERG="ergebnis"; TRAIN_DIR="trained_models/wakeword"
fi
# Nachtmodus: <anzahl>|<sprache>|<text>. Aussprache per espeak geprüft: "Luci" klingt englisch wie
# "Lu-sai" und fehlt hier; Gegenbeispiele, die fast wie "Lucy" klingen (Luzie, lucid, loosely), auch.
NACHT_POS=("12000|en|Lucy" "6000|en|loo_see" "12000|de|Lucy")
NACHT_NEG=("800|en|Lucky" "800|en|Lucia" "800|en|juicy" "800|en|loose" "800|en|Lust" "800|en|Lucas"
           "800|en|lose it" "800|en|Bruce" "800|en|Lou" "800|en|Susi" "800|en|Lizzy" "800|en|Lisa"
           "600|de|Luft" "600|de|Lupe" "600|de|Lutz" "600|de|lustig" "600|de|Lust" "600|de|Susi"
           "600|de|Lisa" "600|de|Lose")

log() { printf '\n\033[1;36m==> %s\033[0m\n' "$*"; }
die() { printf '\n\033[1;31mFEHLER: %s\033[0m\n' "$*" >&2; exit 1; }
done_mark() { touch "$W/.done/$1"; }
is_done() { [ -f "$W/.done/$1" ]; }

SELF="$(readlink -f "$0")"

# ---------- Teil 1: interaktiv (sudo-Passwort), dann ab in tmux ----------
if [ -z "${LUCY_INNER:-}" ]; then
    log "Prüfe GPU"
    command -v nvidia-smi >/dev/null || die "nvidia-smi fehlt. Unter WSL: aktuellen NVIDIA-Treiber in WINDOWS installieren (nicht in Ubuntu!)."
    nvidia-smi --query-gpu=name,memory.total --format=csv,noheader || die "GPU nicht erreichbar"

    mkdir -p "$W/.done"
    FREE_GB=$(df -BG --output=avail "$W" | tail -1 | tr -dc '0-9')
    [ "$FREE_GB" -ge 30 ] || die "Nur ${FREE_GB} GB frei in $W, gebraucht werden ca. 30 GB."
    # Unter WSL liegt Ubuntu in einer Datei auf C:. Ist C: voll, wird Linux plötzlich schreibgeschützt.
    if grep -qi microsoft /proc/version 2>/dev/null && [ -d /mnt/c ]; then
        WIN_GB=$(df -BG --output=avail /mnt/c | tail -1 | tr -dc '0-9')
        # Sind Umgebungen und Daten schon da, reicht etwas Luft fürs Training
        NEED_GB=40
        [ -f "$W/.done/features_neg" ] && NEED_GB=5
        [ "$WIN_GB" -ge "$NEED_GB" ] || die "Auf Windows-Laufwerk C: sind nur ${WIN_GB} GB frei, gebraucht werden ca. ${NEED_GB} GB."
    fi
    touch "$W/.schreibtest" 2>/dev/null && rm -f "$W/.schreibtest" || \
        die "Linux-Dateisystem ist schreibgeschützt. In PowerShell 'wsl --shutdown' ausführen und neu starten (oft ist C: voll)."

    log "Installiere System-Pakete (sudo-Passwort von Ubuntu)"
    sudo apt-get update -qq
    sudo apt-get install -y -qq git wget curl unzip ffmpeg libsndfile1 build-essential tmux

    if ! command -v uv >/dev/null && [ ! -x "$HOME/.local/bin/uv" ]; then
        log "Installiere uv"
        curl -LsSf https://astral.sh/uv/install.sh | sh
    fi

    # Neue Datei + mv statt Überschreiben: ein laufendes Training liest sein Skript noch (bash liest
    # zeilenweise nach), Überschreiben an Ort und Stelle würde es durcheinanderbringen.
    SCRIPT="$W/train$SUF.sh"
    if [ "$SELF" != "$SCRIPT" ]; then
        cp "$SELF" "$SCRIPT.neu" && mv -f "$SCRIPT.neu" "$SCRIPT"
    fi
    log "Starte Training in tmux-Sitzung '$SESSION' (Fenster darf zu: tmux attach -t $SESSION)"
    # Nur die eigene Sitzung neu starten; der Nachtmodus lässt ein laufendes normales Training in Ruhe
    tmux kill-session -t "$SESSION" 2>/dev/null || true
    tmux new-session -d -s "$SESSION" \
        "LUCY_INNER=1 LUCY_NACHT='$NACHT' NACHT_BIS='$NACHT_BIS' WAKE_WORD='$WORD' WAKE_DIR='$W' POS_SAMPLES='$POS_SAMPLES' TRAIN_STEPS='$TRAIN_STEPS' bash '$SCRIPT' 2>&1 | tee -a '$W/training$SUF.log'; echo; echo 'Fertig. Enter zum Schliessen.'; read"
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

# --- Sprachbeispiele erzeugen
gen() { # gen <text> <anzahl> <zielordner> [en|de]
    local text="$1" n="$2" out="$3" lang="${4:-en}" tmp model speakers
    if [ "$lang" = de ]; then
        model="$PIPER_MODEL_DE"; speakers=230 # deutsches MLS-Modell hat nur 236 Sprecher
    else
        model="$PIPER_MODEL"; speakers=500
    fi
    tmp="$W/tmp_gen"
    rm -rf "$tmp"
    # Bei vollem GPU-Speicher (das deutsche Modell braucht mehr) mit kleineren Paketen nochmal
    local bs
    for bs in 50 16; do
        rm -rf "$tmp"
        PYTHONPATH="$W/piper-sample-generator" PYTORCH_CUDA_ALLOC_CONF=expandable_segments:True \
            "$PY_PIPER" -m piper_sample_generator "$text" --model "$model" \
            --max-samples "$n" --batch-size "$bs" --max-speakers "$speakers" --output-dir "$tmp" && break
        [ "$bs" = 16 ] && die "Sprachbeispiele für '$text' liessen sich nicht erzeugen"
        log "Erzeugung fehlgeschlagen, versuche mit kleineren Paketen"
    done
    local tag
    tag="${lang}_$(echo "$text" | tr -c 'a-zA-Z0-9' '_')"
    mkdir -p "$out"
    for f in "$tmp"/*.wav; do mv "$f" "$out/${tag}_$(basename "$f")"; done
    rm -rf "$tmp"
}

# Das LibriTTS-Modell (.pt) braucht das Modul piper_train, das nur im Git-Repo liegt (nicht im pip-Paket)
# Die Modell-Konfiguration (.pt.json) liegt ebenfalls dort, daher kommt das Modell in diesen Ordner.
[ -d piper-sample-generator/piper_train ] || { rm -rf piper-sample-generator; git clone -q https://github.com/rhasspy/piper-sample-generator; }
PIPER_MODEL="piper-sample-generator/models/en_US-libritts_r-medium.pt"
if [ ! -s "$PIPER_MODEL" ]; then
    if [ -s models/en_US-libritts_r-medium.pt ]; then
        mv models/en_US-libritts_r-medium.pt "$PIPER_MODEL"
    else
        dl "$PIPER_MODEL" \
            https://github.com/rhasspy/piper-sample-generator/releases/download/v2.0.0/en_US-libritts_r-medium.pt
    fi
fi
PIPER_MODEL_DE="piper-sample-generator/models/de_DE-mls-medium.pt"
# Reste eines abgebrochenen Downloads (älterer Skriptstand) sind kleiner als 150 MB: weg damit
if [ -f "$PIPER_MODEL_DE" ] && [ "$(stat -c %s "$PIPER_MODEL_DE")" -lt 150000000 ]; then rm -f "$PIPER_MODEL_DE"; fi
if [ -n "$NACHT" ] && [ ! -s "$PIPER_MODEL_DE" ]; then
    dl "$PIPER_MODEL_DE" \
        https://github.com/rhasspy/piper-sample-generator/releases/download/v2.0.0/de_DE-mls-medium.pt
fi

# --- Nachtmodus: auf das normale Training warten, dessen Zwischendaten aufräumen, Platz prüfen
gb() { echo $(( $1 / 1024 / 1024 / 1024 )); }
if [ -n "$NACHT" ] && ! is_done "positives$SUF"; then
    if pgrep -f microwakeword.model_train_eval >/dev/null; then
        log "Warte, bis das laufende normale Training fertig ist (GPU-Speicher reicht nicht für beides)"
        while pgrep -f microwakeword.model_train_eval >/dev/null; do sleep 60; done
        sleep 60 # Ergebnis einsammeln lassen
    fi
    [ -s "ergebnis/${NAME}.tflite" ] && log "Normales Modell liegt sicher in $W/ergebnis/"

    # Platzbedarf aus dem normalen Lauf hochrechnen (Bytes pro Beispiel inkl. Merkmale)
    PER_POS=0; PER_ADV=0
    if [ -d positive_samples ] && [ -d positive_features ]; then
        n=$(find positive_samples -name '*.wav' | wc -l)
        [ "$n" -gt 0 ] && PER_POS=$(( $(du -sb positive_samples positive_features | awk '{s+=$1} END {print s}') / n ))
    fi
    if [ -d adversarial_samples ] && [ -d adversarial_features ]; then
        n=$(find adversarial_samples -name '*.wav' | wc -l)
        [ "$n" -gt 0 ] && PER_ADV=$(( $(du -sb adversarial_samples adversarial_features | awk '{s+=$1} END {print s}') / n ))
    fi
    [ "$PER_POS" -gt 0 ] || PER_POS=400000
    [ "$PER_ADV" -gt 0 ] || PER_ADV=$PER_POS

    # Zwischendaten des normalen Laufs werden nicht mehr gebraucht (Ergebnis bleibt)
    log "Räume Zwischendaten des normalen Laufs auf"
    rm -rf positive_samples adversarial_samples positive_features adversarial_features

    NPOS=0; for e in "${NACHT_POS[@]}"; do NPOS=$(( NPOS + ${e%%|*} )); done
    NADV=0; for e in "${NACHT_NEG[@]}"; do NADV=$(( NADV + ${e%%|*} )); done
    NEED=$(( NPOS * PER_POS + NADV * PER_ADV ))
    FREE=$(df -B1 --output=avail "$W" | tail -1 | tr -dc '0-9')
    if grep -qi microsoft /proc/version 2>/dev/null && [ -d /mnt/c ]; then
        WFREE=$(df -B1 --output=avail /mnt/c | tail -1 | tr -dc '0-9')
        [ "$WFREE" -lt "$FREE" ] && FREE=$WFREE
    fi
    RESERVE=$(( 5 * 1024 * 1024 * 1024 ))
    log "Platz: brauche ca. $(gb "$NEED") GB, frei $(gb "$FREE") GB (5 GB bleiben als Reserve)"
    SCALE=100
    if [ $(( NEED + RESERVE )) -gt "$FREE" ]; then
        SCALE=$(( (FREE - RESERVE) * 100 / NEED ))
        [ "$SCALE" -ge 30 ] || die "Zu wenig Platz auf C: für den Nachtlauf (frei $(gb "$FREE") GB, gebraucht $(gb $(( NEED + RESERVE ))) GB)."
        log "Zu wenig Platz für alles: nehme ${SCALE} % der Beispiele"
    fi
    echo "$SCALE" > .nacht_scale
fi
SCALE=$(cat .nacht_scale 2>/dev/null || echo 100)

gen_list() { # gen_list <zielordner> <anzahl|sprache|text>...
    local out="$1" e n lang text; shift
    for e in "$@"; do
        n="${e%%|*}"; e="${e#*|}"; lang="${e%%|*}"; text="${e#*|}"
        n=$(( n * SCALE / 100 ))
        log "  $n× '$text' ($lang)"
        gen "$text" "$n" "$out" "$lang"
    done
}

if ! is_done "positives$SUF"; then
    rm -rf "positive_samples$SUF"
    if [ -n "$NACHT" ]; then
        log "Erzeuge Beispiele für '$WORD' (englische + deutsche Stimmen, GPU)"
        gen_list "positive_samples$SUF" "${NACHT_POS[@]}"
    else
        log "Erzeuge $POS_SAMPLES Beispiele für '$WORD' (GPU)"
        per=$(( POS_SAMPLES / ${#POS_TEXTS[@]} ))
        for t in "${POS_TEXTS[@]}"; do gen "$t" "$per" positive_samples; done
    fi
    done_mark "positives$SUF"
fi

if ! is_done "negatives_tts$SUF"; then
    log "Erzeuge ähnlich klingende Gegenbeispiele"
    rm -rf "adversarial_samples$SUF"
    if [ -n "$NACHT" ]; then
        gen_list "adversarial_samples$SUF" "${NACHT_NEG[@]}"
    else
        for t in "${NEG_TEXTS[@]}"; do gen "$t" 400 adversarial_samples; done
    fi
    done_mark "negatives_tts$SUF"
fi

# --- Hintergrund-Geräusche und Raumhall
to16k() { # to16k <quellordner> <zielordner> <endung>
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

# --- Spektrogramme berechnen (mit zufälligem Hall/Rauschen/Musik)
features() { # features <wav-ordner> <feature-ordner>
    "$PY_TRAIN" - "$1" "$2" <<'EOF'
import os, sys
from mmap_ninja.ragged import RaggedMmap
from microwakeword.audio.augmentation import Augmentation
from microwakeword.audio.clips import Clips
from microwakeword.audio.spectrograms import SpectrogramGeneration

src, out = sys.argv[1], sys.argv[2]
clips = Clips(input_directory=src, file_pattern="*.wav", max_clip_duration_s=None,
              remove_silence=False, random_split_seed=10, split_count=0.1)
augmenter = Augmentation(
    augmentation_duration_s=3.2,
    augmentation_probabilities={
        "SevenBandParametricEQ": 0.1, "TanhDistortion": 0.1, "PitchShift": 0.1,
        "BandStopFilter": 0.1, "AddColorNoise": 0.1, "AddBackgroundNoise": 0.75,
        "Gain": 1.0, "RIR": 0.5,
    },
    impulse_paths=["mit_rirs"], background_paths=["fma_16k", "audioset_16k"],
    background_min_snr_db=-5, background_max_snr_db=10,
    min_jitter_s=0.195, max_jitter_s=0.205,
)
for split, name, rep, slide in (("training", "train", 2, 10), ("validation", "validation", 1, 10), ("testing", "test", 1, 1)):
    d = os.path.join(out, split)
    os.makedirs(d, exist_ok=True)
    spec = SpectrogramGeneration(clips=clips, augmenter=augmenter, slide_frames=slide, step_ms=10)
    RaggedMmap.from_generator(out_dir=os.path.join(d, "wakeword_mmap"),
                              sample_generator=spec.spectrogram_generator(split=name, repeat=rep),
                              batch_size=100, verbose=True)
EOF
}

if ! is_done "features_pos$SUF"; then
    log "Berechne Merkmale der '$WORD'-Beispiele"
    rm -rf "positive_features$SUF"
    features "positive_samples$SUF" "positive_features$SUF"
    done_mark "features_pos$SUF"
fi

if ! is_done "features_neg$SUF"; then
    log "Berechne Merkmale der Gegenbeispiele"
    rm -rf "adversarial_features$SUF"
    features "adversarial_samples$SUF" "adversarial_features$SUF"
    done_mark "features_neg$SUF"
fi

# Nachtmodus: Schrittzahl aus der gemessenen Geschwindigkeit des normalen Laufs, fertig bis NACHT_BIS
# (minus 45 min für Test/Export und 1 h Puffer). Zwei Phasen: erst grob, dann feiner (kleinere Lernrate).
PHASES="$TRAIN_STEPS"
LRS="0.001"
if [ -n "$NACHT" ]; then
    STEPS=$("$PY_TRAIN" - "$NACHT_BIS" <<'EOF'
import datetime as dt, os, sys, yaml
now = dt.datetime.now()
h, m = map(int, sys.argv[1].split(":"))
end = now.replace(hour=h, minute=m, second=0, microsecond=0)
if end <= now:
    end += dt.timedelta(days=1)
# Sekunden pro Schritt inkl. Validierung alle 500 Schritte. Gemessen an einer RTX 3070 (WSL):
# ca. 0,57 s reine Trainingszeit; die Validierung kommt dazu. Standard daher vorsichtig 0,8 s.
per_step = 0.8
try:
    # Nur messen, wenn der normale Lauf wirklich fertig wurde (abgebrochene Läufe verfälschen das)
    t0 = os.path.getmtime("training_parameters.yaml")
    t1 = os.path.getmtime("ergebnis/lucy.tflite")
    with open("training_parameters.yaml") as f:
        n = sum(yaml.safe_load(f)["training_steps"])
    if t1 > t0 and n > 0:
        per_step = max(0.2, (t1 - t0) / n)
except Exception:
    pass
budget = (end - now).total_seconds() - 45 * 60 - 60 * 60
steps = int(budget / per_step) // 1000 * 1000
steps = max(20000, min(150000, steps))
print(f"{per_step:.3f} s/Schritt, Budget {budget/3600:.1f} h -> {steps} Schritte", file=sys.stderr)
print(steps)
EOF
)
    S1=$(( STEPS * 3 / 4 / 1000 * 1000 )); S2=$(( STEPS - S1 ))
    PHASES="$S1,$S2"
    LRS="0.001,0.0001"
fi

# --- Training
log "Schreibe Trainings-Einstellungen (Schritte: $PHASES, Lernraten: $LRS)"
"$PY_TRAIN" - "$PHASES" "$LRS" "$SUF" "$TRAIN_DIR" <<'EOF'
import sys, yaml
steps = [int(x) for x in sys.argv[1].split(",")]
lrs = [float(x) for x in sys.argv[2].split(",")]
suf, train_dir = sys.argv[3], sys.argv[4]
k = len(steps)
def feat(d, w, truth, trunc):
    return {"features_dir": d, "sampling_weight": w, "penalty_weight": 1.0,
            "truth": truth, "truncation_strategy": trunc, "type": "mmap"}
config = {
    "window_step_ms": 10,
    "train_dir": train_dir,
    "features": [
        feat("positive_features" + suf, 2.0, True, "truncate_start"),
        feat("adversarial_features" + suf, 5.0, False, "truncate_start"),
        feat("negative_datasets/speech", 10.0, False, "random"),
        feat("negative_datasets/dinner_party", 10.0, False, "random"),
        feat("negative_datasets/no_speech", 5.0, False, "random"),
        feat("negative_datasets/dinner_party_eval", 0.0, False, "split"),
    ],
    # alle Listen pro Phase gleich lang
    "training_steps": steps,
    "positive_class_weight": [1] * k,
    "negative_class_weight": [20] * k,
    "learning_rates": lrs,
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
with open(f"training_parameters{suf}.yaml", "w") as f:
    yaml.dump(config, f)
EOF

log "Training ($PHASES Schritte)"
"$PY_TRAIN" -m microwakeword.model_train_eval \
    --training_config="training_parameters$SUF.yaml" \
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
    --stride 3 2>&1 | tee "train_eval$SUF.log"

# --- Ergebnis einsammeln
MODEL="$TRAIN_DIR/tflite_stream_state_internal_quant/stream_state_internal_quant.tflite"
[ -s "$MODEL" ] || die "Kein Modell entstanden, siehe $W/train_eval$SUF.log"
LANGS='"en"'
[ -n "$NACHT" ] && LANGS='"en", "de"'
mkdir -p "$ERG"
cp "$MODEL" "$ERG/${NAME}.tflite"
cp "train_eval$SUF.log" "$ERG/train_eval.log"
cp "training_parameters$SUF.yaml" "$ERG/training_parameters.yaml"
cat > "$ERG/${NAME}.json" <<EOF
{
  "type": "micro",
  "wake_word": "${WORD}",
  "author": "L8teNever",
  "model": "${NAME}.tflite",
  "trained_languages": [${LANGS}],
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
cat > "$ERG/LIES-MICH.txt" <<EOF
${WORD}-Wake-Word (microWakeWord), trainiert $(date '+%d.%m.%Y %H:%M').
probability_cutoff in ${NAME}.json ist ein Startwert. Die Testergebnisse am Ende von
train_eval.log zeigen Trefferquote und Fehlauslöser je Schwelle, danach anpassen.
Nur für private, nicht-kommerzielle Nutzung (Lizenzen der Trainingsdaten).
EOF

log "FERTIG: $W/$ERG/${NAME}.tflite"
if grep -qi microsoft /proc/version 2>/dev/null; then
    echo "Im Windows-Explorer: \\\\wsl\$\\Ubuntu${W}/$ERG"
fi
