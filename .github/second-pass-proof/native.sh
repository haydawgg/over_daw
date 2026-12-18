set -euo pipefail
export PROOF_DIR="$RUNNER_TEMP/proof"
mkdir -p "$PROOF_DIR"
cp .github/second-pass-proof/export.rs crates/daw-core/examples/round2_export_fixture.rs
cargo run --locked -p daw-core --example round2_export_fixture | tee "$PROOF_DIR/durations.txt"
# App-only capture adapter: deliver a native file-drop event at the same input
# frame in both builds. The normal file-drop handler, MIDI importer, model and
# editor/renderer are unchanged. Do not modify any product code in the PR.
python3 - <<'PY'
from pathlib import Path
p=Path("crates/daw-ui/src/capture/sequence.rs")
s=p.read_text()
anchor="        let frame = &self.frames[self.index];"
pos=s.index(anchor)
s=s[:pos]+'''        if self.index == 14 {
            #[derive(Debug)]
            struct ProofFile(std::path::PathBuf);
            impl egui::DroppedFile for ProofFile {
                fn path(&self) -> &std::path::Path { &self.0 }
                fn bytes(&self) -> Result<Vec<u8>, String> {
                    std::fs::read(&self.0).map_err(|error| error.to_string())
                }
            }
            let p = std::env::var_os("OVERDAW_PROOF_MIDI").unwrap();
            input.dropped_files.push(Arc::new(ProofFile(p.into())));
        }
'''+s[pos:]
p.write_text(s)
PY
cargo build --locked -p daw-ui --bin daw-ui -p daw-engine --bin overdaw-plugin-host
export XDG_CONFIG_HOME="$RUNNER_TEMP/profile/config" XDG_DATA_HOME="$RUNNER_TEMP/profile/data" XDG_CACHE_HOME="$RUNNER_TEMP/profile/cache" XDG_RUNTIME_DIR="$RUNNER_TEMP/profile/run"
mkdir -p "$XDG_CONFIG_HOME" "$XDG_DATA_HOME/OverDAW" "$XDG_CACHE_HOME" "$XDG_RUNTIME_DIR"; chmod 700 "$XDG_RUNTIME_DIR"
pulseaudio --start --exit-idle-time=-1
pactl load-module module-null-sink sink_name=OverDAWProof rate=48000 channels=2
pactl set-default-sink OverDAWProof
printf 'pcm.!default { type pulse }\nctl.!default { type pulse }\n' > "$RUNNER_TEMP/profile/alsa.conf"
printf '{"audio_setup_complete":true,"output_sample_rate":48000,"output_buffer_size":4096}\n' > "$XDG_DATA_HOME/OverDAW/settings.json"
export ALSA_CONFIG_PATH="$RUNNER_TEMP/profile/alsa.conf" PULSE_LATENCY_MSEC=180 LIBGL_ALWAYS_SOFTWARE=1 WGPU_BACKEND=vulkan LP_NUM_THREADS=2
python3 - <<'PY'
import json,os
frames=[{"x":215,"y":165} for _ in range(56)]
path=os.environ["RUNNER_TEMP"]+"/sequence.json"
with open(path,'w') as f: json.dump(frames,f)
PY
export OVERDAW_CAPTURE=- OVERDAW_CAPTURE_SCRIPT="$RUNNER_TEMP/sequence.json" OVERDAW_CAPTURE_SIZE=1280x800 OVERDAW_CAPTURE_SCALE=1 OVERDAW_CAPTURE_SCENARIO=live-baseline
export OVERDAW_CAPTURE_PROJECT="$PROOF_DIR/blank.overdaw.json" OVERDAW_PROOF_MIDI="$PROOF_DIR/Sparse four-bar song.mid"
timeout 160 xvfb-run -a -s '-screen 0 1440x960x24' target/debug/daw-ui | ffmpeg -y -v error -f image2pipe -framerate 12 -vcodec ppm -i - -an -c:v libx264 -crf 18 -pix_fmt yuv420p -movflags +faststart "$PROOF_DIR/import.mp4"
ffmpeg -v error -i "$PROOF_DIR/import.mp4" -f null -
ffmpeg -y -v error -i "$PROOF_DIR/import.mp4" -vf 'select=eq(n\,49)' -frames:v 1 "$PROOF_DIR/import.png"
ffprobe -v error -select_streams v:0 -show_entries stream=width,height,nb_frames -of csv=p=0 "$PROOF_DIR/import.mp4"
