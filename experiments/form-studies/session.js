// The same throwaway song powers every study. No network, project or profile access.
"use strict";
globalThis.FormSession = (() => {
  const N = 16;
  const tracks = [
    { name: "Kick", code: "BD", sign: "01", pitch: 36, channel: 9 },
    { name: "Rim", code: "RS", sign: "02", pitch: 37, channel: 9 },
    { name: "Wire", code: "BS", sign: "03", pitch: 38, channel: 1 },
    { name: "Glass", code: "KY", sign: "04", pitch: 62, channel: 2 },
  ];
  const seeds = [
    [
      "Wake",
      "A",
      [
        "2000000010001000",
        "0000100000002000",
        "2000000020001000",
        "0002000000001000",
      ],
    ],
    [
      "Climb",
      "B",
      [
        "2000001020000010",
        "0000200000102000",
        "2001100020010001",
        "0002001000020010",
      ],
    ],
    [
      "Fold",
      "C",
      [
        "2000000000001000",
        "0000001020000000",
        "2000001000000100",
        "2000100000200100",
      ],
    ],
    [
      "Rush",
      "D",
      [
        "2000100020011000",
        "0000201000002010",
        "2100201021002010",
        "0021002001020010",
      ],
    ],
  ];
  function create() {
    return {
      bpm: 112,
      order: [0, 1, 2, 3],
      scenes: seeds.map(([name, letter, lines]) => ({
        name,
        letter,
        notes: lines.map((s) => Array.from(s, Number)),
      })),
      mix: [
        [-5, 0],
        [-17, -0.63],
        [-15, -0.15],
        [-11, 0.59],
      ].map(([db, pan]) => ({ db, pan, muted: false })),
    };
  }
  function tickNote(s, scene, track, step) {
    return (s.scenes[scene].notes[track][step] =
      (s.scenes[scene].notes[track][step] + 1) % 3);
  }
  function move(s, scene, index) {
    const old = s.order.indexOf(scene);
    if (
      old === index ||
      old < 0 ||
      !Number.isInteger(index) ||
      index < 0 ||
      index >= s.order.length
    )
      return false;
    s.order.splice(index, 0, s.order.splice(old, 1)[0]);
    return true;
  }
  function clamp(n, lo, hi) {
    return Math.max(lo, Math.min(hi, n));
  }
  function position(s, track, pan, db) {
    s.mix[track].pan = Math.round(clamp(pan, -1, 1) * 100) / 100;
    s.mix[track].db = Math.round(clamp(db, -30, 0));
  }
  function cursor(scene = 0) {
    return { scene, step: -1, queued: null, hold: false };
  }
  function launch(c, target, playing) {
    if (!playing) {
      c.scene = target;
      c.step = -1;
      c.queued = null;
    } else c.queued = target === c.queued || target === c.scene ? null : target;
  }
  function next(s, c) {
    const step = (c.step + 1) % N;
    let launchedCue = null;
    if (step === 0 && c.step >= 0) {
      launchedCue = c.queued;
      c.scene =
        launchedCue ??
        (c.hold
          ? c.scene
          : s.order[(s.order.indexOf(c.scene) + 1) % s.order.length]);
      c.queued = null;
    }
    c.step = step;
    return { scene: c.scene, step, launchedCue };
  }
  function pitchAt(scene, track, step) {
    if (track < 2) return tracks[track].pitch;
    const shape = [
      [0, 0, 3, 5],
      [0, 5, 7, 3],
      [-5, 2, 0, 5],
      [0, 7, 3, 5],
    ][scene];
    return (
      tracks[track].pitch +
      shape[Math.floor(step / 4)] +
      (track === 3 && step % 4 === 2 ? 7 : 0)
    );
  }
  // MIDI type 1: 480 PPQ; compact tempo track and four named note tracks.
  // Export the written score, not transient live mutes, cue or stage positions.
  function midi(s) {
    const chars = (str) => Array.from(str, (ch) => ch.charCodeAt(0));
    const u32 = (n) => [n >>> 24, (n >>> 16) & 255, (n >>> 8) & 255, n & 255];
    const vlq = (n) => {
      const b = [n & 127];
      while ((n >>>= 7)) b.unshift(128 | (n & 127));
      return b;
    };
    const chunk = (data) => [...chars("MTrk"), ...u32(data.length), ...data];
    const tempo = Math.round(60_000_000 / s.bpm);
    const out = [
      ...chars("MThd"),
      ...u32(6),
      0,
      1,
      0,
      5,
      1,
      224,
      ...chunk([
        0,
        255,
        81,
        3,
        tempo >>> 16,
        (tempo >>> 8) & 255,
        tempo & 255,
        0,
        255,
        88,
        4,
        4,
        2,
        24,
        8,
        0,
        255,
        47,
        0,
      ]),
    ];
    tracks.forEach((t, tr) => {
      let last = 0;
      const data = [0, 255, 3, t.name.length, ...chars(t.name)];
      if (tr > 1) data.push(0, 192 | t.channel, tr === 2 ? 38 : 10);
      s.order.forEach((id, bar) => {
        s.scenes[id].notes[tr].forEach((v, step) => {
          if (!v) return;
          const at = (bar * N + step) * 120,
            pitch = pitchAt(id, tr, step);
          data.push(
            ...vlq(at - last),
            144 | t.channel,
            pitch,
            v === 2 ? 112 : 72,
            96,
            128 | t.channel,
            pitch,
            0,
          );
          last = at + 96;
        });
      });
      data.push(...vlq(s.order.length * N * 120 - last), 255, 47, 0);
      out.push(...chunk(data));
    });
    return Uint8Array.from(out);
  }
  return {
    N,
    tracks,
    create,
    tickNote,
    move,
    position,
    cursor,
    launch,
    next,
    pitchAt,
    midi,
    clamp,
  };
})();
