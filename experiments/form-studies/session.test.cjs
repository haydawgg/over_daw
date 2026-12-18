"use strict";
const { test } = require("node:test");
const assert = require("node:assert/strict");
require("./session.js");
const S = globalThis.FormSession;

test("all sections expose four editable 16-step voices; fixtures are independent copies", () => {
  const a = S.create(),
    b = S.create();
  assert.deepEqual(a.order, [0, 1, 2, 3]);
  for (const scene of a.scenes) {
    assert.equal(scene.notes.length, 4);
    for (const row of scene.notes) {
      assert.equal(row.length, 16);
      assert.ok(row.every((v) => [0, 1, 2].includes(v)));
    }
  }
  const baseline = a.scenes[0].notes[0][0];
  for (let i = 0; i < 3; i++)
    assert.equal(S.tickNote(a, 0, 0, 0), (baseline + i + 1) % 3);
  S.tickNote(a, 0, 0, 0);
  assert.equal(b.scenes[0].notes[0][0], baseline);
});

test("reordering moves by stable scene identity; notes and edits go along", () => {
  const s = S.create();
  S.tickNote(s, 1, 2, 3);
  const notes = structuredClone(s.scenes[1]);
  assert.equal(S.move(s, 1, 3), true);
  assert.deepEqual(s.order, [0, 2, 3, 1]);
  assert.deepEqual(s.scenes[s.order[3]], notes);
  for (const index of [-1, 4, 1.2]) {
    assert.equal(S.move(s, 1, index), false);
  }
  assert.equal(S.move(s, 99, 0), false);
  assert.equal(S.move(s, 1, 3), false);
});

test("scene switches never interrupt a sixteenth-note phrase", () => {
  const s = S.create(),
    c = S.cursor(0);
  assert.deepEqual(S.next(s, c), { scene: 0, step: 0, launchedCue: null });
  S.launch(c, 2, true);
  for (let i = 1; i < 16; i++)
    assert.deepEqual(S.next(s, c), { scene: 0, step: i, launchedCue: null });
  assert.deepEqual(S.next(s, c), { scene: 2, step: 0, launchedCue: 2 });
  assert.equal(c.queued, null);
  assert.deepEqual(S.next(s, c), { scene: 2, step: 1, launchedCue: null });
});

test("last cue wins; tapping it again or the active section clears it; stopped cues select immediately", () => {
  const c = S.cursor(0);
  S.launch(c, 3, true);
  S.launch(c, 1, true);
  assert.equal(c.queued, 1);
  S.launch(c, 1, true);
  assert.equal(c.queued, null);
  S.launch(c, 2, true);
  S.launch(c, 0, true);
  assert.equal(c.queued, null);
  S.launch(c, 2, false);
  assert.equal(c.scene, 2);
  assert.equal(c.step, -1);
});

test("hold repeats current bar, queued cue overrides hold, releasing follows the edited order", () => {
  const s = S.create(),
    c = S.cursor(2);
  c.step = 15;
  c.hold = true;
  assert.deepEqual(S.next(s, c), { scene: 2, step: 0, launchedCue: null });
  S.launch(c, 3, true);
  c.step = 15;
  assert.deepEqual(S.next(s, c), { scene: 3, step: 0, launchedCue: 3 });
  S.move(s, 0, 1);
  c.hold = false;
  c.step = 15;
  assert.deepEqual(S.next(s, c), { scene: 1, step: 0, launchedCue: null });
});

test("stereo and decibel changes clamp consistently at all four field edges", () => {
  const s = S.create();
  S.position(s, 2, 4, 25);
  assert.equal(s.mix[2].pan, 1);
  assert.equal(s.mix[2].db, 0);
  S.position(s, 2, -5, -48);
  assert.equal(s.mix[2].pan, -1);
  assert.equal(s.mix[2].db, -30);
  S.position(s, 2, 0.046, -12.6);
  assert.equal(s.mix[2].pan, 0.05);
  assert.equal(s.mix[2].db, -13);
});

// Parse the standard chunks and variable-length delta times rather than
// asserting only a header signature or the bytes of a golden download.
function parse(bytes) {
  const b = Buffer.from(bytes);
  assert.equal(b.toString("ascii", 0, 4), "MThd");
  assert.equal(b.readUInt32BE(4), 6);
  assert.equal(b.readUInt16BE(8), 1);
  assert.equal(b.readUInt16BE(10), 5);
  assert.equal(b.readUInt16BE(12), 480);
  let pos = 14;
  const tracks = [];
  while (pos < b.length) {
    assert.equal(b.toString("ascii", pos, pos + 4), "MTrk");
    const end = pos + 8 + b.readUInt32BE(pos + 4);
    pos += 8;
    let tick = 0;
    const events = [];
    while (pos < end) {
      let n = 0,
        v;
      do {
        v = b[pos++];
        n = n * 128 + (v & 127);
      } while (v & 128);
      tick += n;
      const op = b[pos++];
      if (op === 255) {
        const type = b[pos++],
          len = b[pos++];
        events.push({ tick, type, meta: b.subarray(pos, pos + len) });
        pos += len;
      } else {
        const p = b[pos++],
          v = (op & 240) === 192 ? undefined : b[pos++];
        events.push({ tick, op, p, v });
      }
    }
    assert.equal(pos, end);
    tracks.push(events);
  }
  return tracks;
}
test("MIDI exports the edited four-track arrangement on a 480-PPQ grid, including rests", () => {
  const s = S.create();
  S.move(s, 2, 0);
  S.tickNote(s, 2, 1, 0);
  const data = S.midi(s),
    parsed = parse(data);
  assert.equal(parsed.length, 5);
  assert.equal(parsed[0][0].meta.readUIntBE(0, 3), Math.round(60e6 / 112));
  for (const [i, list] of parsed.slice(1).entries()) {
    assert.equal(list[0].meta.toString(), S.tracks[i].name);
    assert.equal(list.at(-1).type, 47);
    assert.equal(list.at(-1).tick, 4 * 16 * 120);
    const on = list.filter((e) => (e.op & 240) === 144),
      off = list.filter((e) => (e.op & 240) === 128);
    const expected = s.order.flatMap((id, bar) =>
      s.scenes[id].notes[i].flatMap((v, j) =>
        v
          ? [[(bar * 16 + j) * 120, S.pitchAt(id, i, j), v === 2 ? 112 : 72]]
          : [],
      ),
    );
    assert.deepEqual(
      on.map((e) => [e.tick, e.p, e.v]),
      expected,
    );
    assert.deepEqual(
      off.map((e) => [e.tick, e.p]),
      expected.map(([t, p]) => [t + 96, p]),
    );
  }
  s.mix[0].muted = true;
  S.position(s, 1, 1, -29);
  assert.deepEqual(S.midi(s), data);
});
