"use strict";
globalThis.FormViews = (function () {
  const { tracks, N } = FormSession;
  const num = (n) => String(n).padStart(2, "0");
  const eyebrow = (k, v) =>
    `<div class="eyebrow"><span class="pip"></span>${k} <span class="slash">/</span> ${v}</div>`;
  const icon = (i) => ["◒", "╱", "∿", "✦"][i];
  const levelText = (v) => ["rest", "hit", "accent"][v];
  const panText = (n) =>
    n === 0
      ? "Center"
      : `${Math.round(Math.abs(n) * 100)}% ${n < 0 ? "L" : "R"}`;
  function pattern(s, id) {
    const paths = s.scenes[id].notes
      .map((row, i) => {
        const y = i * 9 + 6;
        return (
          `<path d="M0 ${y}H156" opacity=".2" stroke="currentColor"/>` +
          row
            .map((v, j) =>
              v
                ? `<rect x="${j * 10}" y="${y - (v === 2 ? 3 : 1.5)}" width="${v === 2 ? 6 : 4}" height="${v === 2 ? 6 : 3}" fill="currentColor"/>`
                : "",
            )
            .join("")
        );
      })
      .join("");
    return `<svg class="pattern" aria-hidden="true" viewBox="0 0 156 39" preserveAspectRatio="none">${paths}</svg>`;
  }
  function heading(k, v, title, desc, aside) {
    return `<header class="study-head"><div>${eyebrow(k, v)}<h1>${title}</h1><p class="lede">${desc}</p></div>${aside || ""}</header>`;
  }
  function cut(s, c, u, playing) {
    const id = u.edit,
      scene = s.scenes[id],
      order = s.order,
      idx = order.indexOf(id);
    const folio = `<div class="folio" aria-label="Score identification"><div class="regmark">⌖</div><div><span>SESSION Nº 004</span><strong>Glass Transit</strong></div><div class="folio-rule"></div><span>4 SECTIONS<br>16 STEPS / BAR</span></div>`;
    const form = order
      .map((p, i) => {
        const sc = s.scenes[p];
        return `<button class="strip ink-${sc.letter}${p === id ? " is-edited" : ""}" type="button" draggable="true" data-do="edit" data-v="${p}" data-key="edit-${p}" aria-pressed="${p === id}" aria-label="Edit ${sc.name}, section ${i + 1}"><span class="strip-top"><span>BAR ${num(i + 1)}</span><span class="handle" aria-hidden="true">⠿</span></span><span class="strip-name">${sc.name}<i>${sc.letter}</i></span>${pattern(s, p)}</button>`;
      })
      .join("");
    const beats = Array.from(
      { length: N },
      (_, j) =>
        `<span class="step-col ${j < 8 ? "first8" : "last8"}">${j % 4 === 0 ? num(j / 4 + 1) : "·"}</span>`,
    ).join("");
    const notes = scene.notes
      .map(
        (r, tr) =>
          `<div class="note-row"><span class="voice-label"><b>${icon(tr)}</b>${tracks[tr].name}</span>` +
          r
            .map(
              (v, j) =>
                `<button type="button" role="button" data-do="note" data-tr="${tr}" data-v="${j}" data-key="n-${tr}-${j}" data-step="${j}" data-val="${v}" class="note ${j % 4 === 0 ? "down" : ""} ${j < 8 ? "first8" : "last8"}" aria-label="${scene.name}, ${tracks[tr].name}, step ${j + 1}: ${levelText(v)}" tabindex="${u.noteFocus === tr * N + j ? "0" : "-1"}"><i></i></button>`,
            )
            .join("") +
          "</div>",
      )
      .join("");
    return (
      heading(
        "Form study 01",
        "Score editor",
        "Cut <em>Sheet.</em>",
        "Edit the song like a paper score. Move a strip; the music moves with it.",
        folio,
      ) +
      `<section class="cut-form"><div class="capline"><h2><b>01</b> Song form</h2><span>SELECT OR DRAG A STRIP</span></div><div class="strips">${form}</div></section>
       <div class="cut-lower"><section class="score" data-page="${u.page}"><div class="capline"><h2><b>02</b> Note proof</h2><span>${scene.letter} / ${scene.name.toUpperCase()}</span></div>
       <div class="score-body"><div class="page-tools"><span>STEPS</span>${[0, 1].map((v) => `<button data-do="page" data-v="${v}" data-key="pg${v}" aria-pressed="${u.page === v}">${v ? "09–16" : "01–08"}</button>`).join("")}</div><div class="beat-row"><span>BEAT</span>${beats}</div>${notes}</div>
       <div class="score-legend"><span><i></i> Rest</span><span><i></i> Hit</span><span><i></i> Accent</span><small>Click to cycle · Arrows to move</small></div></section>
       <aside class="edit-docket"><div class="capline"><h2><b>03</b> Edit strip</h2><span>${num(idx + 1)}/04</span></div><div class="docket-center"><div class="docket-letter">${scene.letter}</div><div><strong>${scene.name}</strong><small>${scene.notes.flat().filter(Boolean).length} HITS · 1 BAR</small></div></div><div class="move">${[-1, 1].map((d) => `<button type="button" data-do="move" data-v="${d}" data-key="move${d}" ${idx + d < 0 || idx + d >= 4 ? "disabled" : ""}>${d < 0 ? "← Earlier" : "Later →"}</button>`).join("")}</div><button type="button" class="strip-audition" data-do="audition" data-key="audition" ${playing ? "disabled" : ""}>Play from ${scene.name}</button></aside></div>`
    );
  }
  function fieldInspector(s, u) {
    const tr = u.track,
      m = s.mix[tr];
    return `<div class="field-read"><span class="tag">SELECTED SOURCE</span><div class="voice-title"><span class="badge">${num(tr + 1)}</span><h2>${tracks[tr].name}</h2></div></div>
      <label class="fader"><span>Stereo pan <output id="pan-read">${panText(m.pan)}</output></span><input id="f-pan" data-do="pan" data-key="f-pan" type="range" aria-label="Stereo pan" min="-100" max="100" value="${Math.round(m.pan * 100)}"></label>
      <label class="fader"><span>Level <output id="db-read">${m.db} dB</output></span><input id="f-db" data-do="db" data-key="f-db" type="range" aria-label="Source level in decibels" min="-30" max="0" value="${m.db}"></label>
      <button type="button" class="mute-field" data-do="mute" data-v="${tr}" data-key="f-mute" aria-pressed="${m.muted}">${m.muted ? "Unmute source" : "Mute source"}</button>`;
  }
  function field(s, c, u) {
    const signal = `<div class="rx-stamp"><span>MONITOR</span><b>A</b><span>STEREO / 02</span></div>`;
    const nodes = tracks
      .map(
        (t, tr) =>
          `<button type="button" class="source${tr === u.track ? " selected" : ""}${s.mix[tr].muted ? " muted" : ""}" data-do="source" data-tr="${tr}" data-key="source-${tr}" aria-pressed="${tr === u.track}" aria-label="Position ${t.name}" style="left:${(s.mix[tr].pan + 1) * 50}%;top:${(-s.mix[tr].db / 30) * 100}%"><span class="orb shape-${tr}">${t.sign}</span><strong>${t.name}</strong></button>`,
      )
      .join("");
    return (
      heading(
        "Form study 02",
        "Spatial mixer",
        'Sound Field<span class="field-dot">.</span>',
        "Place each voice in the stereo field. Left to right is pan; height is level.",
        signal,
      ) +
      `<div class="field-layout"><section class="scope" aria-label="Interactive stereo field"><div class="scope-legend"><span><i></i> STEREO IMAGE</span><span>XY / POST-TRIM</span></div>
      <div class="plot" id="plot"><svg class="plot-lines" aria-hidden="true" viewBox="0 0 1000 380" preserveAspectRatio="none"><defs><pattern id="dots" width="17" height="17" patternUnits="userSpaceOnUse"><circle cx="8" cy="8" r="1.1" fill="#7faaa1" opacity=".34"/></pattern></defs><rect width="1000" height="380" fill="url(#dots)"/><g fill="none" stroke="currentColor" vector-effect="non-scaling-stroke" opacity=".32"><path d="M0 0H1000V380H0Z M250 0V380 M500 0V380 M750 0V380 M0 95H1000 M0 190H1000 M0 285H1000"/><path d="M500 380L3 96 M500 380L997 96"/><path d="M405 380A95 76 0 0 1 595 380 M305 380 A195 144 0 0 1 695 380 M180 380 A320 224 0 0 1 820 380 M30 380 A470 310 0 0 1 970 380"/></g></svg>
      <span class="axis gain g0">0</span><span class="axis gain g1">−15</span><span class="axis gain g2">−30</span><span class="axis side left">L</span><span class="axis side mid">C</span><span class="axis side right">R</span>${nodes}</div>
      <div class="scope-footer"><span>← L &nbsp; PAN &nbsp; R →</span><span>↑ LEVEL / dB</span></div></section>
      <aside class="field-inspector" id="field-inspector">${fieldInspector(s, u)}</aside></div>
      <div class="channel-roster">${tracks.map((t, tr) => `<button type="button" data-do="pick" data-v="${tr}" data-key="pick${tr}" class="rack-ch${u.track === tr ? " selected" : ""}" aria-pressed="${u.track === tr}"><span class="rack-index">${t.sign}</span><strong>${t.name}</strong><i class="pulse" data-pulse="${tr}"></i></button>`).join("")}</div>`
    );
  }
  function disc(s, id) {
    const circles = s.scenes[id].notes
      .map((row, tr) => {
        const r = 116 - tr * 19,
          circ = 2 * Math.PI * r,
          seg = circ / 16;
        return (
          `<circle cx="150" cy="150" r="${r}" fill="none" stroke="currentColor" opacity=".12" stroke-width="8"/>` +
          row
            .map((v, j) =>
              !v
                ? ""
                : `<circle cx="150" cy="150" r="${r}" fill="none" stroke="currentColor" opacity="${v === 2 ? 1 : 0.57}" stroke-width="${v === 2 ? 9 : 5}" stroke-dasharray="${seg * 0.65} ${circ - seg * 0.65}" transform="rotate(${j * 22.5 - 90} 150 150)"/>`,
            )
            .join("")
        );
      })
      .join("");
    return `<svg class="disc" viewBox="0 0 300 300" aria-hidden="true"><circle cx="150" cy="150" r="139" fill="none" stroke="currentColor"/><circle cx="150" cy="150" r="133" fill="none" stroke="currentColor" stroke-dasharray="1 7" opacity=".5"/>${circles}<circle cx="150" cy="150" r="43" fill="none" stroke="currentColor"/><text x="150" y="167" text-anchor="middle">${s.scenes[id].letter}</text><path id="needle" d="M150 15v73" stroke="currentColor" stroke-width="2"/></svg>`;
  }
  function cue(s, c, u, playing) {
    const cur = s.scenes[c.scene];
    return (
      heading(
        "Form study 03",
        "Live launcher",
        'Cue Desk<span class="cue-period">.</span>',
        "Choose what comes next. Cue a section while playing; it takes over on the next bar.",
        `<div class="ticket"><b>GT</b><i></i><span>GLASS TRANSIT<br>LIVE EDITION</span></div>`,
      ) +
      `<div class="cue-layout"><section class="air-panel"><header><span><i class="air-dot"></i>${playing ? "ON AIR" : "ON DECK"}</span><span>PROGRAM / ${cur.letter}</span></header><div class="air-core">${disc(s, c.scene)}<div class="air-type"><span>SECTION ${num(s.order.indexOf(c.scene) + 1)}</span><h2>${cur.name}</h2><strong id="cue-count">${playing ? num(c.step + 1) : "––"}<small> /16</small></strong></div></div><footer><b id="air-next">${c.queued === null ? (c.hold ? "HOLDING THIS SECTION" : "FOLLOWING SONG FORM") : `NEXT BAR → ${s.scenes[c.queued].name.toUpperCase()}`}</b><button data-do="hold" data-key="hold" aria-pressed="${c.hold}">${c.hold ? "Release hold" : "Hold section"}</button></footer></section>
      <section class="launch-bank"><div class="bank-head"><h2>Cue bank</h2><span>QUANTIZE <b>1 BAR</b></span></div>${s.order
        .map((id, i) => {
          const sc = s.scenes[id],
            current = id === c.scene,
            queued = id === c.queued;
          return `<button type="button" class="cue-row${current ? " current" : ""}${queued ? " queued" : ""}" data-do="cue" data-v="${id}" data-key="cue${id}" aria-label="${playing ? "Cue" : "Select"} ${sc.name}${queued ? ", queued" : current ? ", current" : ""}"><kbd>${i + 1}</kbd><span><b>${sc.name}</b><small>${current ? (playing ? "ON AIR" : "ON DECK") : queued ? "QUEUED · NEXT BAR" : playing ? "CUE NEXT BAR" : "SELECT SECTION"}</small></span>${pattern(s, id)}<svg class="cue-mark" viewBox="0 0 16 16" aria-hidden="true">${current ? '<circle cx="8" cy="8" r="3" fill="currentColor"/>' : queued ? '<path d="M2 2v8h10 M8 6l4 4-4 4"/>' : '<path d="M3 13L13 3 M4 3h9v9"/>'}</svg></button>`;
        })
        .join("")}</section></div>`
    );
  }
  return { cut, field, cue, fieldInspector, panText, num, levelText };
})();
