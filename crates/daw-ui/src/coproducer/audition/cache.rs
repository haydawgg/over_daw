//! Session-local offline WAVs. Never cache approval, role assignments, or
//! comparison verdicts. Every hit still passes through the normal file checks.
use super::*;
use daw_plugins::Kernel;
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    sync::Mutex,
    sync::atomic::AtomicUsize,
    time::{Instant, SystemTime},
};

const BUDGET: usize = 128 * 1024 * 1024;
type Key = [u8; 32];

struct DigestWriter(Sha256);
impl io::Write for DigestWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.update(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Clone, Default)]
pub(in crate::coproducer) struct Cache(Arc<Mutex<VecDeque<Entry>>>);

struct Entry {
    key: Key,
    wav: Arc<[u8]>,
    mix: Value,
}
impl Entry {
    fn size(&self) -> usize {
        self.key.len() + self.wav.len()
    }
}

fn is_deterministic_builtin(c: &daw_core::ClapPluginConfig, instrument: bool) -> bool {
    if c.bundle_path != "builtin:overdaw" || c.isolated {
        return false;
    }
    if instrument {
        matches!(
            c.plugin_id.as_str(),
            id if id == daw_plugins::DRUMS_ID || id == daw_plugins::FmKeys::INFO.id
        )
    } else {
        let id = c.plugin_id.as_str();
        id == daw_plugins::EQ_ID
            || id == daw_plugins::COMPRESSOR_ID
            || id == daw_plugins::LIMITER_ID
            || id == daw_plugins::DELAY_ID
            || id == daw_plugins::REVERB_ID
            || id == daw_plugins::SATURATOR_ID
            || id == daw_plugins::Chorus::INFO.id
    }
}

pub(super) fn reproducible(p: &Project) -> bool {
    // Only pure-DSP built-ins with fixed seeds/state. No sample files, external
    // plug-ins, or isolated processes whose state may change between bounces.
    p.master_effects
        .iter()
        .all(|c| is_deterministic_builtin(c, false))
        && p.tracks.iter().all(|t| {
            t.audio_clips.is_empty()
                && t.frozen.is_none()
                && t.legacy_clap_effect.is_none()
                && t.clap_effects
                    .iter()
                    .all(|c| is_deterministic_builtin(c, false))
                && t.clap_instrument
                    .as_ref()
                    .is_none_or(|c| is_deterministic_builtin(c, true))
        })
}

fn engine() -> Option<(PathBuf, u64, SystemTime)> {
    let exe = std::env::current_exe().ok()?;
    let meta = fs::metadata(&exe).ok()?;
    Some((exe, meta.len(), meta.modified().ok()?))
}

fn key(job: &McpBounce) -> Option<Key> {
    if !reproducible(&job.project) {
        return None;
    }
    let mut args = job.args.clone();
    args.remove("output_path");
    // Stream the actual worker input (including plug-in state and transport)
    // straight into SHA-256 so the cache holds 32-byte keys, not full JSON copies.
    let mut hasher = DigestWriter(Sha256::new());
    serde_json::to_writer(&mut hasher, &(engine()?, &job.project, &job.origin, args)).ok()?;
    Some(hasher.0.finalize().into())
}

impl Cache {
    pub(super) fn for_worker(&self, render: Renderer) -> Option<Self> {
        std::ptr::fn_addr_eq(render, offline as Renderer).then(|| self.clone())
    }

    fn get(&self, key: &Key) -> Option<(Arc<[u8]>, Value)> {
        let mut entries = self.0.lock().ok()?;
        let i = entries.iter().position(|e| &e.key == key)?;
        let hit = entries.remove(i)?;
        let result = (hit.wav.clone(), hit.mix.clone());
        entries.push_back(hit);
        Some(result)
    }

    fn store(&self, key: Key, path: &Path, report: &Value) {
        if report["partial"] != false
            || report["latency_capped"] != false
            || !report["mix"].is_object()
            || !fs::metadata(path)
                .is_ok_and(|m| m.len() > 44 && m.len() <= BUDGET.saturating_sub(key.len()) as u64)
        {
            return;
        }
        let Ok(wav) = fs::read(path) else { return };
        // Do not retain a malformed, incomplete, or unexpected render.
        let Ok(reader) = hound::WavReader::new(wav.as_slice()) else {
            return;
        };
        let spec = reader.spec();
        if spec.channels != 2
            || spec.sample_rate != RATE
            || reader.duration() == 0
            || Some(u64::from(reader.duration())) != report["render"]["frames"].as_u64()
            || wav.len() < reader.len() as usize * usize::from(spec.bits_per_sample / 8) + 44
        {
            return;
        }
        let entry = Entry {
            key,
            wav: wav.into(),
            mix: report["mix"].clone(),
        };
        let Ok(mut entries) = self.0.lock() else {
            return;
        };
        let mut bytes = entries.iter().map(Entry::size).sum::<usize>() + entry.size();
        while bytes > BUDGET || entries.len() >= 24 {
            let Some(old) = entries.pop_front() else {
                return;
            };
            bytes -= old.size();
        }
        entries.push_back(entry);
    }
}

#[derive(Default)]
pub(in crate::coproducer) struct Run {
    pub cache: Option<Cache>,
    hits: AtomicUsize,
    fresh: AtomicUsize,
    captured: AtomicUsize,
}

impl Run {
    pub fn new(cache: Option<Cache>) -> Self {
        Self {
            cache,
            ..Default::default()
        }
    }
    pub fn stats(&self, start: Instant) -> Value {
        json!({"elapsed_ms":start.elapsed().as_millis(),"reused":self.hits.load(Ordering::Relaxed),"rendered":self.fresh.load(Ordering::Relaxed),"captured":self.captured.load(Ordering::Relaxed)})
    }

    pub fn bounce(
        &self,
        job: McpBounce,
        cancel: &AtomicBool,
        render: &impl Fn(McpBounce, &AtomicBool) -> Result<Value, String>,
    ) -> Result<Value, String> {
        if cancel.load(Ordering::Relaxed) {
            return Err("Audition cancelled".into());
        }
        let lookup = self.cache.as_ref().and_then(|c| Some((c, key(&job)?)));
        let path = PathBuf::from(
            job.args["output_path"]
                .as_str()
                .ok_or("Missing bounce path")?,
        );
        if let Some((cache, k)) = &lookup
            && let Some((wav, mix)) = cache.get(k)
        {
            fs::write(path, wav).map_err(|e| e.to_string())?;
            self.hits.fetch_add(1, Ordering::Relaxed);
            return Ok(json!({"mix":mix, "partial":false, "latency_capped":false}));
        }
        self.fresh.fetch_add(1, Ordering::Relaxed);
        let report = render(job, cancel)?;
        if report["captured"] == true {
            self.captured.fetch_add(1, Ordering::Relaxed);
        }
        if let Some((cache, k)) = lookup
            && !cancel.load(Ordering::Relaxed)
        {
            cache.store(k, &path, &report);
        }
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daw_core::ClapPluginConfig;
    use std::cell::Cell;

    #[test]
    fn cache_reuses_audio_but_rechecks_the_entire_protected_interval() {
        let mut base = Project::default();
        let track = base.add_track("Lead").unwrap();
        let clip = base.add_clip(track, "Lead", 0, 7680).unwrap();
        base.add_note(track, clip, 60, 80, 0, 240).unwrap();
        let mut new = base.clone();
        new.clip_mut(track, clip).unwrap().notes[0].pitch = 65;
        let cache = Cache::default();
        let run = |cache, range| {
            let brief = critique::Brief {
                focus: None,
                combination: false,
                locked_parent: None,
                exact: true,
                letter: 'A',
                goals: vec![],
                proposal: new.clone(),
            };
            render_comparison(
                vec![base.clone(), new.clone()],
                Some(vec![brief]),
                None,
                range,
                &AtomicBool::new(false),
                cache,
                |job, _| {
                    daw_mcp::analysis::bounce_and_analyze_project(&job.project, None, &job.args)
                },
            )
            .unwrap()
        };
        let cold = run(Some(cache.clone()), [0, 3840]);
        let repeat = run(Some(cache.clone()), [0, 3840]);
        assert_eq!(cold.render_stats["rendered"], 4);
        assert_eq!(repeat.render_stats["reused"], 4);
        for (a, b) in cold.versions.iter().zip(&repeat.versions) {
            assert!(a.blocked.is_none());
            assert_eq!(a.blocked, b.blocked);
            assert_eq!(a.raw.left_slice(), b.raw.left_slice());
            assert_eq!(a.raw.right_slice(), b.raw.right_slice());
            assert_eq!(a.mix, b.mix);
        }
        // Shorten the selection to the exact note end. The same cached
        // full-song WAVs now contain a release in the protected region.
        let narrow = run(Some(cache), [0, 240]);
        let fresh = run(None, [0, 240]);
        assert_eq!(narrow.render_stats["reused"], 2);
        assert_eq!(narrow.versions[1].blocked, fresh.versions[1].blocked);
        assert!(
            narrow.versions[1]
                .blocked
                .as_ref()
                .unwrap()
                .contains("after"),
            "{:?}",
            narrow.versions[1].blocked
        );
    }

    #[test]
    fn render_keys_include_state_and_tail_and_never_reuse_unstable_plugins() {
        let mut project = Project::default();
        let t = project.add_track("Test").unwrap();
        project.track_mut(t).unwrap().clap_instrument = Some(ClapPluginConfig {
            bundle_path: "builtin:overdaw".into(),
            plugin_id: "org.overdaw.drums".into(),
            ..Default::default()
        });
        let dir = tempfile::tempdir().unwrap();
        let args = json!({"range":"song","tail_secs":0.5,"output_path":dir.path().join("a.wav")});
        let mut job = McpBounce {
            project,
            origin: None,
            args: args.as_object().unwrap().clone(),
        };
        let a = key(&job).unwrap();
        job.args.insert("tail_secs".into(), json!(2.0));
        assert_ne!(a, key(&job).unwrap());
        job.args.insert("tail_secs".into(), json!(0.5));
        job.project
            .track_mut(t)
            .unwrap()
            .clap_instrument
            .as_mut()
            .unwrap()
            .state_blob = vec![1, 2].into();
        assert_ne!(a, key(&job).unwrap());
        let effect = ClapPluginConfig {
            plugin_id: "unstable.delay".into(),
            ..Default::default()
        };
        job.project.master_effects.push(effect);
        let run = Run::new(Some(Cache::default()));
        for i in 0..2 {
            job.project.master_effects[0].state_blob = vec![i].into();
            assert!(key(&job).is_none());
            let counter = Cell::new(0u8);
            let worker = |j: McpBounce, _: &AtomicBool| {
                counter.set(counter.get() + 1);
                fs::write(j.args["output_path"].as_str().unwrap(), [counter.get(); 64]).unwrap();
                Ok(json!({"partial":false,"latency_capped":false,"mix":{}}))
            };
            for expected in 1..=2 {
                let request = McpBounce {
                    project: job.project.clone(),
                    origin: None,
                    args: job.args.clone(),
                };
                run.bounce(request, &AtomicBool::new(false), &worker)
                    .unwrap();
                assert_eq!(fs::read(dir.path().join("a.wav")).unwrap()[0], expected);
            }
        }
        assert_eq!(run.fresh.load(Ordering::Relaxed), 4);
        assert_eq!(run.hits.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn deterministic_builtins_are_cacheable_with_digest_keys() {
        let mut p = Project::default();
        let t = p.add_track("Keys").unwrap();
        p.track_mut(t).unwrap().clap_instrument = Some(ClapPluginConfig {
            bundle_path: "builtin:overdaw".into(),
            plugin_id: daw_plugins::FmKeys::INFO.id.into(),
            ..Default::default()
        });
        for fx in [
            daw_plugins::EQ_ID,
            daw_plugins::COMPRESSOR_ID,
            daw_plugins::REVERB_ID,
            daw_plugins::Chorus::INFO.id,
        ] {
            p.track_mut(t).unwrap().clap_effects.push(ClapPluginConfig {
                bundle_path: "builtin:overdaw".into(),
                plugin_id: fx.into(),
                ..Default::default()
            });
        }
        assert!(reproducible(&p));
        let job = McpBounce {
            project: p.clone(),
            origin: None,
            args: json!({"range":"song","tail_secs":0.5,"output_path":"/tmp/x.wav"})
                .as_object()
                .unwrap()
                .clone(),
        };
        assert_eq!(key(&job).unwrap().len(), 32);

        let mut isolated = p.clone();
        isolated.track_mut(t).unwrap().clap_effects[0].isolated = true;
        assert!(!reproducible(&isolated));

        let mut sampler = p;
        sampler.track_mut(t).unwrap().clap_instrument = Some(ClapPluginConfig {
            bundle_path: "builtin:overdaw".into(),
            plugin_id: daw_plugins::SAMPLER_ID.into(),
            ..Default::default()
        });
        assert!(!reproducible(&sampler));
    }
}
