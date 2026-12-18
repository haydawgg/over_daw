// An audition synth for the fixture, not the native OverDAW engine. All sound
// is generated after the user's Play gesture and stopped when the tab is hidden.
"use strict";
globalThis.FormAudio = class {
  constructor(session, cursor, beat, stopped) {
    Object.assign(this, {
      session,
      cursor,
      beat,
      stopped,
      ctx: null,
      bus: [],
      gen: 0,
      playing: false,
    });
  }
  async start() {
    const token = ++this.gen;
    if (!this.ctx) {
      const Audio = globalThis.AudioContext || globalThis.webkitAudioContext;
      if (!Audio) throw Error("This browser has no Web Audio output.");
      this.ctx = new Audio();
      const ctx = this.ctx;
      this.master = ctx.createGain();
      this.master.gain.value = 0;
      this.master.connect(ctx.destination);
      this.bus = this.session.mix.map(() => {
        const g = ctx.createGain(),
          p = ctx.createStereoPanner();
        g.connect(p);
        p.connect(this.master);
        return { g, p };
      });
      const samples = ctx.createBuffer(
        1,
        Math.ceil(ctx.sampleRate * 0.09),
        ctx.sampleRate,
      );
      let seed = 834;
      const b = samples.getChannelData(0);
      for (let k = 0; k < b.length; k++) {
        seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
        b[k] = (2 * seed) / 4294967296 - 1;
      }
      this.noise = samples;
      ctx.onstatechange = () => {
        if (this.playing && ctx.state !== "running") this.stop();
      };
    }
    await this.ctx.resume();
    if (token !== this.gen) return;
    this.playing = true;
    this.cursor.step = -1;
    this.bus.forEach((_, i) => this.syncMix(i));
    const now = this.ctx.currentTime;
    this.master.gain.cancelScheduledValues(now);
    this.master.gain.setTargetAtTime(0.55, now, 0.008);
    this.due = now + 0.012;
    const poll = () => {
      if (token !== this.gen) return;
      const t = this.ctx.currentTime,
        dt = 60 / this.session.bpm / 4;
      if (this.due < t - dt) this.due = t + 0.008; // No burst of stale notes after a suspended frame.
      if (this.due <= t + 0.018) {
        const beat = FormSession.next(this.session, this.cursor),
          { scene, step } = beat;
        const at = Math.max(this.due, t + 0.002);
        this.session.scenes[scene].notes.forEach((row, tr) => {
          if (row[step]) this.note(scene, tr, step, row[step], at);
        });
        this.beat(beat);
        this.due += dt;
      }
      this.timer = setTimeout(poll, 9);
    };
    poll();
  }
  syncMix(i) {
    if (!this.ctx || !this.bus[i]) return;
    const m = this.session.mix[i],
      at = this.ctx.currentTime,
      b = this.bus[i];
    b.g.gain.setTargetAtTime(m.muted ? 0 : 10 ** (m.db / 20), at, 0.012);
    b.p.pan.setTargetAtTime(m.pan, at, 0.012);
  }
  note(scene, track, step, vel, at) {
    const ctx = this.ctx,
      dur = [0.24, 0.083, 0.18, 0.32][track],
      env = ctx.createGain();
    const loud = (vel === 2 ? 1 : 0.62) * [0.85, 0.42, 0.64, 0.53][track];
    env.gain.setValueAtTime(0.0001, at);
    env.gain.exponentialRampToValueAtTime(loud, at + 0.004);
    env.gain.exponentialRampToValueAtTime(0.0001, at + dur);
    env.connect(this.bus[track].g);
    let source, filter;
    if (track === 1) {
      source = ctx.createBufferSource();
      source.buffer = this.noise;
      filter = ctx.createBiquadFilter();
      filter.type = "bandpass";
      filter.frequency.value = 1900;
      filter.Q.value = 0.72;
    } else {
      source = ctx.createOscillator();
      source.type =
        track === 2 ? "sawtooth" : track === 3 ? "triangle" : "sine";
      const hz =
        440 * 2 ** ((FormSession.pitchAt(scene, track, step) - 69) / 12);
      source.frequency.setValueAtTime(track === 0 ? 130 : hz, at);
      if (track === 0)
        source.frequency.exponentialRampToValueAtTime(43, at + 0.105);
      if (track === 2) {
        filter = ctx.createBiquadFilter();
        filter.type = "lowpass";
        filter.frequency.setValueAtTime(900, at);
        filter.frequency.exponentialRampToValueAtTime(150, at + dur);
      }
    }
    if (filter) {
      source.connect(filter);
      filter.connect(env);
    } else source.connect(env);
    source.onended = () => {
      source.disconnect();
      filter?.disconnect();
      env.disconnect();
    };
    source.start(at);
    source.stop(at + dur);
  }
  stop() {
    const canceledCue = this.cursor.queued;
    this.gen++;
    clearTimeout(this.timer);
    this.playing = false;
    this.cursor.step = -1;
    this.cursor.queued = null;
    if (this.ctx) {
      const t = this.ctx.currentTime;
      this.master.gain.cancelScheduledValues(t);
      this.master.gain.setTargetAtTime(0, t, 0.006);
    }
    this.stopped(canceledCue);
  }
};
