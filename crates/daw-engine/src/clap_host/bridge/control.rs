//! Main-thread controls, state snapshots and native editors.

use super::*;

pub(super) fn parameters(
    chain: &mut ph::Chain,
    clap: bool,
) -> Result<Vec<ClapParamInfo>, ClapHostError> {
    let mut params = Vec::new();
    for (info, value) in chain
        .parameters(0)
        .map_err(load_error)?
        .into_iter()
        .take(MAX_PARAM_COUNT as usize)
    {
        let Ok(id) = u32::try_from(info.id) else {
            continue;
        };
        if id == u32::MAX || info.flags.hidden {
            continue;
        }
        // CLAP projects store plain values. VST3 and AU host controls use normalized values.
        let (min, max) = if clap {
            let detail = chain.parameter_details(0, info.id).map_err(load_error)?;
            (detail.plain_at_zero, detail.plain_at_one)
        } else {
            (0., 1.)
        };
        if !min.is_finite() || !max.is_finite() || max <= min {
            continue;
        }
        let plain = |v: f64| min + v.clamp(0., 1.) * (max - min);
        let default = info.default_value.unwrap_or(0.);
        let value = plain(value.unwrap_or(default));
        params.push(ClapParamInfo {
            id,
            name: info.title,
            module: String::new(),
            min_value: min,
            max_value: max,
            default_value: plain(default),
            value,
            display: format!("{value:.3}"),
            is_stepped: clap && info.flags.discrete,
            is_readonly: info.flags.read_only || !info.flags.automatable,
        });
    }
    params.sort_unstable_by_key(|p| p.id);
    Ok(params)
}

pub(super) fn restore(chain: &mut ph::Chain, clap: bool, blob: &[u8]) -> Result<(), ClapHostError> {
    if let Some(values) = parse_param_snapshot(blob) {
        for (id, value) in values {
            if !value.is_finite() {
                continue;
            }
            let id = u64::from(id);
            let normalized = if clap {
                chain
                    .parameter_to_normalized(0, id, value)
                    .map_err(state_error)?
            } else {
                value
            };
            chain
                .set_parameter(0, id, normalized)
                .map_err(state_error)?;
        }
        return Ok(());
    }
    let state = if clap {
        ph::PluginState::new(&chain.plugins()[0], blob.to_vec(), None)
    } else {
        ph::PluginState::from_bytes(blob).map_err(state_error)?
    };
    chain
        .restore_state(0, &state, ph::StatePurpose::Project)
        .map_err(state_error)
}

impl Control {
    /// Audio-thread safe: reads only the shared flag. The audio side sets it
    /// on IPC failure and [`Self::poll`] sets it when the helper exits.
    /// Never lock `chain` here: the main thread holds it across blocking
    /// helper IPC (up to the 2 s / 10 s timeouts), which would stall the
    /// audio callback that publishes telemetry through this check.
    pub(in crate::clap_host) fn failed(&self) -> bool {
        self.shared.failed.load(Ordering::Acquire)
    }
    /// Main-thread check that also asks the helper monitor directly, so a
    /// save or preset write right after a crash never waits for a poll.
    pub(in crate::clap_host) fn failed_now(&self) -> bool {
        if self.failed() {
            return true;
        }
        let exited = self
            .chain
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .helper_monitor()
            .exit_status()
            .is_some();
        if exited {
            self.shared.failed.store(true, Ordering::Release);
        }
        exited
    }
    pub(in crate::clap_host) fn pending(&self) -> bool {
        self.shared.pending.load(Ordering::Acquire) && !self.failed_now()
    }
    pub(in crate::clap_host) fn take_dirty(&self) -> bool {
        self.shared.dirty.swap(false, Ordering::AcqRel)
    }
    pub(in crate::clap_host) fn take_rescan(&mut self) -> bool {
        std::mem::take(&mut self.rescan)
    }
    /// Whether the plug-in needs a reload to apply a timing change.
    pub(in crate::clap_host) fn take_reload(&mut self) -> bool {
        std::mem::take(&mut self.reload)
    }
    /// The most recently reported native tail, in frames.
    pub(in crate::clap_host) fn tail(&self) -> u32 {
        self.tail
    }
    pub(in crate::clap_host) fn poll(&mut self) {
        if self.offline || self.last_poll.elapsed() < Duration::from_millis(100) {
            return;
        }
        self.last_poll = Instant::now();
        let mut chain = self
            .chain
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if chain.helper_monitor().exit_status().is_some() {
            self.shared.failed.store(true, Ordering::Release);
            return;
        }
        if let Some(status) = chain.realtime_status() {
            if status.stalled > Duration::from_secs(2) || status.failures != 0 {
                self.shared.failed.store(true, Ordering::Release);
                return;
            }
            if status.resync {
                match chain.resync_realtime() {
                    // The node's delay compensation was fixed at load.
                    // A resync that moved the latency needs a reload.
                    Ok(latency) => self.reload |= latency != self.endpoint_latency,
                    Err(_) => {
                        self.shared.failed.store(true, Ordering::Release);
                        return;
                    }
                }
            }
        }
        // Latency, tail and restart announcements (VST3 restartComponent,
        // CLAP latency.changed, AU property changes) arrive here.
        if let Ok(batch) = chain.take_changes() {
            let timings = batch
                .changes
                .iter()
                .filter(|change| change.slot == 0)
                .map(|change| change.timing)
                .chain(
                    batch
                        .resync_required
                        .then(|| batch.snapshot.first().copied().flatten())
                        .flatten(),
                );
            for timing in timings {
                self.reload |= timing.restart_required || timing.latency_changed;
                self.tail = match timing.tail {
                    ph::Tail::Samples(n) => n.min(CLAP_INFINITE_TAIL),
                    _ => CLAP_INFINITE_TAIL,
                };
            }
        }
        if let Ok(batch) = chain.take_parameter_events(0)
            && (batch.resync_required || !batch.events.is_empty())
        {
            self.rescan = true;
            if batch.resync_required
                || batch.events.iter().any(|e| {
                    matches!(
                        e,
                        ph::ParameterEvent::Dirty { dirty: true }
                            | ph::ParameterEvent::Value { .. }
                            | ph::ParameterEvent::EndEdit { .. }
                            | ph::ParameterEvent::ValuesChanged
                    )
                })
            {
                self.shared.dirty.store(true, Ordering::Release);
            }
        }
    }
    pub(in crate::clap_host) fn save(&mut self) -> Result<Vec<u8>, ClapHostError> {
        if self.failed_now() {
            return Err(state_error("The plug-in helper stopped responding"));
        }
        if self.pending() {
            return Err(state_error(
                "Plug-in edit is still processing. Retry after playback advances",
            ));
        }
        let mut chain = self
            .chain
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let state = chain.save_state(0, ph::StatePurpose::Project);
        match state {
            Ok(s) if !s.component().is_empty() || s.controller().is_some_and(|c| !c.is_empty()) => {
                Ok(if self.clap {
                    s.component().to_vec()
                } else {
                    s.to_bytes()
                })
            }
            Err(e) if !matches!(e, ph::Error::Operation { .. }) => Err(state_error(e)),
            other => {
                if let Err(e) = other
                    && chain.capabilities(0).map_err(state_error)?.plugin.state
                        != ph::Support::Unsupported
                {
                    return Err(state_error(e));
                }
                let values = chain.parameters(0).map_err(state_error)?;
                let mut bytes = PARAM_SNAPSHOT_MAGIC.to_vec();
                bytes.extend_from_slice(&0u32.to_le_bytes());
                for (info, v) in values {
                    let Some(v) = v else { continue };
                    let Ok(i) = self
                        .params
                        .binary_search_by_key(&info.id, |p| u64::from(p.id))
                    else {
                        continue;
                    };
                    let p = &self.params[i];
                    if p.is_readonly {
                        continue;
                    }
                    let value = p.min_value + v * (p.max_value - p.min_value);
                    bytes.extend_from_slice(&p.id.to_le_bytes());
                    bytes.extend_from_slice(&value.to_le_bytes());
                }
                let count = ((bytes.len() - 8) / 12) as u32;
                bytes[4..8].copy_from_slice(&count.to_le_bytes());
                Ok(bytes)
            }
        }
    }
    pub(in crate::clap_host) fn restore(&mut self, blob: &[u8]) -> Result<(), ClapHostError> {
        if !self.offline {
            return Err(state_error("Reload the isolated instance to restore state"));
        }
        restore(
            &mut self
                .chain
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            self.clap,
            blob,
        )
    }
    pub(in crate::clap_host) fn list_params(&mut self) -> Vec<ClapParamInfo> {
        if let Ok(values) = self
            .chain
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .parameters(0)
        {
            for (info, v) in values {
                if let Some(v) = v
                    && let Ok(i) = self
                        .params
                        .binary_search_by_key(&info.id, |p| u64::from(p.id))
                {
                    let p = &mut self.params[i];
                    p.value = p.min_value + v * (p.max_value - p.min_value);
                    p.display = format!("{:.3}", p.value);
                }
            }
        }
        self.params.clone()
    }
    pub(in crate::clap_host) fn format(&mut self, id: u32, value: f64) -> Option<String> {
        let p = self.params.iter().find(|p| p.id == id)?;
        self.chain
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .parameter_text(0, u64::from(id), normalize(value, p.min_value, p.max_value))
            .ok()
    }
    pub(in crate::clap_host) fn open(&self) -> Result<(), ClapHostError> {
        self.chain
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .open_editor(0)
            .map_err(|e| ClapHostError::Editor(e.to_string()))
    }
    pub(in crate::clap_host) fn close(&self) {
        let _ = self
            .chain
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .close_editor(0);
    }
    pub(in crate::clap_host) fn editor_open(&self) -> bool {
        self.chain
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .editor_open(0)
            .unwrap_or(false)
    }
}
