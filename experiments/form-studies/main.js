(function () {
  "use strict";
  const S = FormSession,
    V = FormViews,
    s = S.create(),
    c = S.cursor();
  const u = { view: "cut", edit: 0, track: 2, page: 0, noteFocus: 0 };
  const $ = (s) => document.querySelector(s),
    $$ = (s) => Array.from(document.querySelectorAll(s));
  const stage = $("#stage"),
    undo = $("#undo"),
    play = $("#play"),
    hist = [];
  let dragScene = null,
    gesture = null,
    rangeGesture = null,
    shown = -1,
    pending = false;
  const audio = new FormAudio(s, c, beat, (canceledCue) => {
    pending = false;
    paint();
    if (canceledCue !== null) say("Playback stopped. Queued cue cleared.");
  });
  function say(text) {
    $("#status").textContent = text;
  }
  function snapshot() {
    return JSON.stringify(s);
  }
  function remember(label, data = snapshot()) {
    hist.push({ label, data });
    if (hist.length > 32) hist.shift();
    historyState();
  }
  function historyState() {
    undo.disabled = !hist.length;
    undo.title = hist.length ? `Undo: ${hist.at(-1).label}` : "Nothing to undo";
  }
  function viewName(view) {
    return { cut: "Cut Sheet", field: "Sound Field", cue: "Cue Desk" }[view];
  }
  function transport() {
    const on = audio.playing;
    play.querySelector("b").textContent = on
      ? "Stop demo"
      : pending
        ? "Starting…"
        : "Play demo";
    play.setAttribute("aria-pressed", String(on));
    play.setAttribute("aria-label", on ? "Stop demo" : "Play demo");
    $("#led").classList.toggle("on", on);
    $("#transport-state").textContent = on ? "PLAYING" : "STOPPED";
    $("#position").textContent =
      `${V.num(s.order.indexOf(c.scene) + 1)}.${V.num(Math.floor(Math.max(0, c.step) / 4) + 1)}`;
  }
  function paint(focusKey) {
    const focus =
      focusKey ||
      (stage.contains(document.activeElement)
        ? document.activeElement.dataset.key
        : null);
    document.body.dataset.view = u.view;
    $$("nav button[data-view]").forEach((b) =>
      b.setAttribute("aria-pressed", String(b.dataset.view === u.view)),
    );
    stage.innerHTML = V[u.view](s, c, u, audio.playing);
    if (focus)
      stage
        .querySelector(`[data-key="${focus}"]:not(:disabled)`)
        ?.focus({ preventScroll: true });
    shown = c.scene;
    transport();
    marks();
    historyState();
  }
  function marks() {
    const on = audio.playing,
      step = c.step;
    if (u.view === "cut") {
      $$(".note.beating").forEach((b) => b.classList.remove("beating"));
      if (on && u.edit === c.scene)
        $$(`.note[data-step="${step}"]`).forEach((b) =>
          b.classList.add("beating"),
        );
      $$(".strip").forEach((b) =>
        b.classList.toggle("sounding", on && Number(b.dataset.v) === c.scene),
      );
    } else if (u.view === "field") {
      $$(".pulse").forEach((b) => {
        const t = Number(b.dataset.pulse);
        b.classList.toggle(
          "lit",
          on && !!s.scenes[c.scene].notes[t][step] && !s.mix[t].muted,
        );
      });
    } else {
      const count = $("#cue-count"),
        needle = $("#needle");
      count.firstChild.nodeValue = on ? V.num(step + 1) : "––";
      needle.setAttribute(
        "transform",
        `rotate(${Math.max(0, step) * 22.5} 150 150)`,
      );
    }
  }
  function beat({ launchedCue }) {
    if (c.scene !== shown && u.view === "cue") paint();
    else {
      shown = c.scene;
      marks();
      transport();
    }
    if (launchedCue !== null) say(`${s.scenes[launchedCue].name} started playing.`);
  }
  function setView(v) {
    if (!["cut", "field", "cue"].includes(v)) return;
    u.view = v;
    gesture = null;
    rangeGesture = null;
    dragScene = null;
    say("");
    paint();
  }
  async function toggle() {
    if (audio.playing || pending) {
      audio.stop();
      return;
    }
    pending = true;
    transport();
    try {
      await audio.start();
    } catch {
      audio.stop();
      say(
        "Audio could not start here. Try a browser with Web Audio, or explore the score and download its MIDI.",
      );
    } finally {
      pending = false;
      paint();
    }
  }
  function changeNote(tr, st) {
    remember("edit note");
    u.noteFocus = tr * S.N + st;
    const v = S.tickNote(s, u.edit, tr, st);
    paint(`n-${tr}-${st}`);
    say(
      `${s.scenes[u.edit].name} · ${S.tracks[tr].name} · step ${st + 1}: ${V.levelText(v)}.`,
    );
  }
  function move(id, idx) {
    const old = snapshot();
    if (!S.move(s, id, idx)) return;
    remember("move strip", old);
    u.edit = id;
    paint(`edit-${id}`);
    say(`${s.scenes[id].name} is now bar ${idx + 1}.`);
  }
  function selectSource(tr, rerender = true) {
    u.track = tr;
    if (rerender) paint();
    else {
      $("#field-inspector").innerHTML = V.fieldInspector(s, u);
      updateMix();
    }
  }
  function updateMix() {
    if (u.view !== "field") return;
    $$(".source").forEach((n) => {
      const i = Number(n.dataset.tr),
        m = s.mix[i];
      n.style.left = `${(m.pan + 1) * 50}%`;
      n.style.top = `${(-m.db / 30) * 100}%`;
      n.classList.toggle("selected", i === u.track);
      n.classList.toggle("muted", m.muted);
      n.setAttribute("aria-pressed", String(i === u.track));
    });
    $$(".rack-ch").forEach((n) => {
      const selected = Number(n.dataset.v) === u.track;
      n.classList.toggle("selected", selected);
      n.setAttribute("aria-pressed", String(selected));
    });
    const m = s.mix[u.track];
    $("#f-pan").value = Math.round(m.pan * 100);
    $("#f-db").value = m.db;
    $("#pan-read").textContent = V.panText(m.pan);
    $("#db-read").textContent = `${m.db} dB`;
    $("#f-pan").setAttribute("aria-valuetext", V.panText(m.pan));
    $("#f-db").setAttribute("aria-valuetext", `${m.db} decibels`);
  }
  function setMix(tr, pan, db) {
    S.position(s, tr, pan, db);
    audio.syncMix(tr);
    updateMix();
  }
  function launch(id) {
    S.launch(c, id, audio.playing);
    paint();
    say(
      !audio.playing
        ? `${s.scenes[id].name} selected as the start section.`
        : c.queued === null
          ? "Cue cleared."
          : `${s.scenes[c.queued].name} is queued for the next bar.`,
    );
  }
  function undoEdit() {
    const old = hist.pop();
    if (!old) return;
    Object.assign(s, JSON.parse(old.data));
    s.mix.forEach((_, i) => audio.syncMix(i));
    paint();
    say(`Undid ${old.label}.`);
  }
  function reset() {
    const prior = snapshot();
    audio.stop();
    Object.assign(s, S.create());
    Object.assign(c, S.cursor());
    Object.assign(u, { edit: 0, track: 2, page: 0, noteFocus: 0 });
    remember("reset demo", prior);
    s.mix.forEach((_, i) => audio.syncMix(i));
    paint();
    say("Restored the original score and mix. Undo restores your edits.");
  }
  function exportMidi() {
    const blob = new Blob([S.midi(s)], { type: "audio/midi" }),
      url = URL.createObjectURL(blob),
      a = document.createElement("a");
    a.href = url;
    a.download = "Glass Transit.mid";
    a.click();
    setTimeout(() => URL.revokeObjectURL(url), 5000);
    say("Score MIDI exported. In OverDAW, choose File → Import MIDI.");
  }
  $("nav").addEventListener("click", (e) => {
    const b = e.target.closest("[data-view]");
    if (b) setView(b.dataset.view);
  });
  play.addEventListener("click", toggle);
  undo.addEventListener("click", undoEdit);
  $("#reset").addEventListener("click", reset);
  $("#save-midi").addEventListener("click", exportMidi);
  stage.addEventListener("click", (e) => {
    const b = e.target.closest("button[data-do]");
    if (!b) return;
    const v = Number(b.dataset.v),
      tr = Number(b.dataset.tr);
    switch (b.dataset.do) {
      case "edit":
        u.edit = v;
        paint();
        break;
      case "audition":
        if (audio.playing || pending) break;
        S.launch(c, u.edit, false);
        // The strip's button disables during playback. Keep Stop in reach.
        play.focus({ preventScroll: true });
        void toggle();
        break;
      case "note":
        changeNote(tr, v);
        break;
      case "page":
        u.page = v;
        u.noteFocus = Math.floor(u.noteFocus / 16) * 16 + v * 8;
        paint();
        break;
      case "move":
        move(u.edit, s.order.indexOf(u.edit) + v);
        break;
      case "source":
        selectSource(tr, false);
        break;
      case "pick":
        selectSource(v);
        break;
      case "mute":
        remember("source mute");
        s.mix[v].muted = !s.mix[v].muted;
        audio.syncMix(v);
        paint();
        break;
      case "hold":
        c.hold = !c.hold;
        paint();
        say(
          c.hold
            ? "Hold enabled. A queued cue still takes priority."
            : "Release: follow song form.",
        );
        break;
      case "cue":
        launch(v);
        break;
    }
  });
  stage.addEventListener("dragstart", (e) => {
    const b = e.target.closest(".strip");
    if (!b) return;
    dragScene = Number(b.dataset.v);
    e.dataTransfer.effectAllowed = "move";
    e.dataTransfer.setData("text/plain", String(dragScene));
  });
  stage.addEventListener("dragover", (e) => {
    const b = e.target.closest(".strip");
    if (b && dragScene !== null) {
      e.preventDefault();
      e.dataTransfer.dropEffect = "move";
      b.classList.add("drop");
    }
  });
  stage.addEventListener("dragleave", (e) =>
    e.target.closest(".strip")?.classList.remove("drop"),
  );
  stage.addEventListener("drop", (e) => {
    const b = e.target.closest(".strip");
    if (!b || dragScene === null) return;
    e.preventDefault();
    b.classList.remove("drop");
    move(dragScene, s.order.indexOf(Number(b.dataset.v)));
    dragScene = null;
  });
  stage.addEventListener("dragend", () => {
    dragScene = null;
    $$(".strip.drop").forEach((b) => b.classList.remove("drop"));
  });
  // Dragging a source is a single pointer gesture; do not let the browser
  // convert its release into a tap or fling on the following control.
  stage.addEventListener(
    "touchstart",
    (e) => {
      if (e.target.closest(".source") && e.touches.length === 1)
        e.preventDefault();
    },
    { passive: false },
  );
  stage.addEventListener("pointerdown", (e) => {
    const n = e.target.closest(".source");
    if (!n || e.button !== 0 || !e.isPrimary) return;
    const tr = Number(n.dataset.tr);
    selectSource(tr, false);
    const r = $("#plot").getBoundingClientRect(),
      m = s.mix[tr];
    gesture = {
      id: e.pointerId,
      tr,
      old: snapshot(),
      r,
      x: e.clientX,
      y: e.clientY,
      pan: m.pan,
      db: m.db,
    };
    n.setPointerCapture(e.pointerId);
  });
  stage.addEventListener("pointermove", (e) => {
    if (!gesture || gesture.id !== e.pointerId) return;
    const g = gesture;
    setMix(
      g.tr,
      g.pan + ((e.clientX - g.x) / g.r.width) * 2,
      g.db - ((e.clientY - g.y) / g.r.height) * 30,
    );
  });
  function finishDrag(e) {
    if (!gesture || e.pointerId !== gesture.id) return;
    const g = gesture;
    gesture = null;
    if (e.type === "pointercancel") {
      setMix(g.tr, g.pan, g.db);
      return;
    }
    if (g.old !== snapshot()) remember("move source", g.old);
  }
  stage.addEventListener("pointerup", finishDrag);
  stage.addEventListener("pointercancel", finishDrag);
  stage.addEventListener("lostpointercapture", finishDrag);
  stage.addEventListener("input", (e) => {
    const id = e.target.id;
    if (!["f-db", "f-pan"].includes(id)) return;
    if (!rangeGesture || rangeGesture.id !== id)
      rangeGesture = { id, old: snapshot() };
    const m = s.mix[u.track],
      v = Number(e.target.value);
    setMix(u.track, id === "f-pan" ? v / 100 : m.pan, id === "f-db" ? v : m.db);
  });
  function saveRange() {
    if (!rangeGesture) return;
    const r = rangeGesture;
    rangeGesture = null;
    if (r.old !== snapshot()) remember("adjust source", r.old);
  }
  stage.addEventListener("change", saveRange);
  stage.addEventListener("focusout", saveRange);
  stage.addEventListener("keydown", (e) => {
    const dirs = {
        ArrowLeft: [-1, 0],
        ArrowRight: [1, 0],
        ArrowUp: [0, -1],
        ArrowDown: [0, 1],
      },
      d = dirs[e.key];
    if (!d) return;
    const key = e.target.dataset.do;
    if (key === "note") {
      e.preventDefault();
      const tr = S.clamp(Number(e.target.dataset.tr) + d[1], 0, 3),
        st = S.clamp(Number(e.target.dataset.v) + d[0], 0, 15);
      u.page = +(st >= 8);
      u.noteFocus = tr * 16 + st;
      paint(`n-${tr}-${st}`);
    } else if (key === "source") {
      e.preventDefault();
      const tr = Number(e.target.dataset.tr);
      selectSource(tr, false);
      const old = snapshot(),
        m = s.mix[tr];
      setMix(tr, m.pan + d[0] * (e.shiftKey ? 0.01 : 0.05), m.db - d[1]);
      if (old !== snapshot()) remember("nudge source", old);
    }
  });
  document.addEventListener("keydown", (e) => {
    if (
      e.defaultPrevented ||
      e.repeat ||
      e.altKey ||
      e.target.matches('input,textarea,select,[contenteditable="true"]')
    )
      return;
    if (e.ctrlKey || e.metaKey) {
      if (e.key.toLowerCase() === "z" && !e.shiftKey) {
        e.preventDefault();
        undoEdit();
      }
      return;
    }
    if (e.code === "Space" && !e.target.closest("button,a")) {
      e.preventDefault();
      toggle();
    }
    if (u.view === "cue" && /^[1-4]$/.test(e.key)) {
      e.preventDefault();
      launch(s.order[+e.key - 1]);
    }
  });
  // Reflowing to eight visible steps must not leave a hidden roving tab stop.
  matchMedia("(max-width:680px)").addEventListener("change", () => {
    if (u.view === "cut") {
      u.page = +(u.noteFocus % 16 >= 8);
      paint();
    }
  });
  document.addEventListener("visibilitychange", () => {
    if (document.hidden && (audio.playing || pending)) audio.stop();
  });
  window.addEventListener("pagehide", () => audio.stop());
  setView({ "#field": "field", "#cue": "cue" }[location.hash] || "cut");
})();
