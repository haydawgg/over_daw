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
    pub(in crate::clap_host) fn failed(&self) -> bool {
        self.shared.failed.load(Ordering::Acquire)
            || self
                .chain
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .helper_monitor()
                .exit_status()
                .is_some()
    }
    pub(in crate::clap_host) fn pending(&self) -> bool {
        self.shared.pending.load(Ordering::Acquire) && !self.failed()
    }
    pub(in crate::clap_host) fn take_dirty(&self) -> bool {
        self.shared.dirty.swap(false, Ordering::AcqRel)
    }
    pub(in crate::clap_host) fn take_rescan(&mut self) -> bool {
        std::mem::take(&mut self.rescan)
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
        if chain.helper_monitor().exit_status().is_some()
            || chain.realtime_status().is_some_and(|status| {
                status.stalled > Duration::from_secs(2)
                    || status.failures != 0
                    || (status.resync && chain.resync_realtime().is_err())
            })
        {
            self.shared.failed.store(true, Ordering::Release);
            return;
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
        if self.failed() {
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
