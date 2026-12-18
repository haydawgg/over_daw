"""Optional end-to-end QA: python -m pip install playwright; playwright install chromium.
Run with --help for local Chromium and capture options. No server or login required.
"""
import argparse
from pathlib import Path
from playwright.sync_api import sync_playwright, expect

ROOT = Path(__file__).resolve().parent
args = argparse.ArgumentParser()
args.add_argument("--browser", help="Use this Chromium executable instead of Playwright's")
args.add_argument("--entry", type=Path, default=ROOT / "index.html")
args.add_argument("--captures", type=Path, help="Write screenshots and the MIDI download here")
opt = args.parse_args()
if opt.captures:
    opt.captures.mkdir(exist_ok=True, parents=True)

# Observe the real output after the demo's master gain, not simulated meter UI.
probe = """
(() => {
  const connect = AudioNode.prototype.connect;
  AudioNode.prototype.connect = function(dst,...args) {
    if(dst===this.context.destination && !window.probeRms){
      const splitter=this.context.createChannelSplitter(2);connect.call(this,splitter);
      const meters=[0,1].map(i=>{const a=this.context.createAnalyser();a.fftSize=2048;connect.call(splitter,a,i);return a;});
      window.probeRms=()=>meters.map(a=>{const v=new Float32Array(a.fftSize);a.getFloatTimeDomainData(v);return Math.sqrt(v.reduce((n,x)=>n+x*x,0)/v.length);});
    }
    return connect.call(this,dst,...args);
  };
})();
"""

def tab(p, name):
    p.locator(f'nav [data-view="{name}"]').click()
    expect(p.locator("body")).to_have_attribute("data-view", name)

def shot(p, name):
    if opt.captures:
        p.screenshot(path=opt.captures / (name + ".png"), full_page=True)

def desktop(browser):
    ctx = browser.new_context(viewport={"width":1280,"height":800}, accept_downloads=True)
    ctx.add_init_script(probe)
    p=ctx.new_page()
    errors=[]; requests=[]
    p.on("pageerror", lambda e: errors.append(str(e)))
    p.on("request", lambda r: requests.append(r.url))
    p.goto(opt.entry.resolve().as_uri())
    for mode in ["cut","field","cue"]:
        tab(p,mode)
        shot(p,"desktop-"+mode)
        assert p.evaluate("document.documentElement.scrollWidth===innerWidth")
    tab(p,"cut")
    wake=p.get_by_role("button",name="Edit Wake,",exact=False)
    climb=p.get_by_role("button",name="Edit Climb,",exact=False)
    wake.drag_to(climb)
    expect(wake).to_have_attribute("aria-label","Edit Wake, section 2")
    cell=p.locator('[data-key="n-0-1"]')
    cell.click();expect(cell).to_have_attribute("data-val","1")
    cell.press("ArrowDown");expect(p.locator('[data-key="n-1-1"]')).to_be_focused()
    tab(p,"cue");expect(p.locator(".cue-row").first).to_contain_text("Climb")
    tab(p,"cut");expect(cell).to_have_attribute("data-val","1")
    export=p.get_by_role("button", name="Export score MIDI", exact=True)
    expect(p.locator("#midi-scope")).to_be_visible()
    expect(export).to_have_accessible_description("Mix and live cues are not exported.")
    with p.expect_download() as dl: export.click()
    d=dl.value;assert d.suggested_filename.endswith(".mid")
    data=Path(d.path()).read_bytes();assert data.startswith(b"MThd")
    if opt.captures: (opt.captures/"browser-edited.mid").write_bytes(data)
    p.locator("#undo").click();expect(cell).to_have_attribute("data-val","0")
    p.locator("#undo").click();expect(wake).to_have_attribute("aria-label","Edit Wake, section 1")

    tab(p,"field")
    source=p.locator('[data-key="source-2"]'); plot=p.locator("#plot")
    a=source.bounding_box();r=plot.bounding_box()
    p.mouse.move(a["x"]+a["width"]/2,a["y"]+a["height"]/2);p.mouse.down()
    p.mouse.move(a["x"]+a["width"]/2+0.23*r["width"],a["y"]+a["height"]/2-0.2*r["height"],steps=10);p.mouse.up()
    assert abs(int(p.locator("#f-pan").input_value())-31)<=1
    expect(p.locator("#db-read")).to_have_text("-9 dB")
    p.locator("#undo").click()
    expect(p.locator("#db-read")).to_have_text("-15 dB")
    source.focus();source.press("ArrowRight");expect(p.locator("#pan-read")).to_have_text("10% L")
    for tr in [0,1,3]:
        p.locator(f'[data-key="pick{tr}"]').click();p.locator('[data-do="mute"]').click()
    p.locator('[data-key="pick2"]').click();p.locator("#f-pan").press("Home")
    p.locator("#play").click();expect(p.locator("#transport-state")).to_have_text("PLAYING")
    p.wait_for_function("window.probeRms && probeRms()[0] > .002 && probeRms()[1] < .0001", timeout=5500)
    p.locator("#f-pan").press("End")
    p.wait_for_function("probeRms()[1] > .002 && probeRms()[0] < .0001",timeout=5500)
    p.locator('[data-do="mute"]').click();p.wait_for_timeout(400)
    assert max(p.evaluate('probeRms()')) < .0001
    p.locator("#reset").click();expect(p.locator("#transport-state")).to_have_text("STOPPED")

    # Picking an edit strip is not a seek. The shared Play button must agree
    # with the stopped readout even after editing and moving between views.
    tab(p,"cue");p.locator('[data-key="cue2"]').click()
    expect(p.locator(".air-type h2")).to_have_text("Fold")
    tab(p,"cut");p.locator('[data-key="edit-1"]').click()
    expect(p.locator("#position")).to_have_text("03.01")
    p.locator("#play").click()
    expect(p.locator(".strip.sounding")).to_contain_text("Fold")
    expect(p.locator(".strip.is-edited")).to_contain_text("Climb")
    p.locator("#play").click()
    p.get_by_role("button", name="Play from Climb", exact=True).press("Enter")
    expect(p.locator(".strip.sounding")).to_contain_text("Climb")
    expect(p.locator("#play")).to_be_focused()
    p.locator("#play").click();expect(p.locator("#transport-state")).to_have_text("STOPPED")

    # On-air feedback must describe the committed cue, not leave it queued.
    # The live region must already be in the accessibility tree while empty.
    p.locator("#reset").click();tab(p,"cue")
    status=p.locator('#status[role="status"][aria-live="polite"][aria-atomic="true"]')
    expect(status).to_be_attached()
    assert p.evaluate('getComputedStyle(document.querySelector("#status")).display') != "none"
    p.locator('[data-key="hold"]').click()
    p.locator("#play").click();p.wait_for_function("document.querySelector('#cue-count').textContent.startsWith('03')")
    p.keyboard.press("4")
    expect(p.locator(".cue-row.queued")).to_contain_text("Rush")
    expect(p.locator(".air-type h2")).to_have_text("Wake")
    expect(status).to_have_text("Rush is queued for the next bar.")
    expect(p.locator(".air-type h2")).to_have_text("Rush", timeout=4000)
    expect(p.locator(".cue-row.queued")).to_have_count(0)
    expect(status).to_have_text("Rush started playing.")
    expect(status).to_be_visible()
    p.wait_for_function("document.querySelector('#cue-count').textContent.startsWith('03')")
    p.keyboard.press("3")
    expect(p.locator(".cue-row.queued")).to_contain_text("Fold")
    p.locator("#play").click();expect(p.locator("#transport-state")).to_have_text("STOPPED")
    expect(p.locator(".cue-row.queued")).to_have_count(0)
    expect(status).to_have_text("Playback stopped. Queued cue cleared.")
    assert not errors,errors
    assert not [url for url in requests if url.startswith(("https:","http:"))],requests
    ctx.close()
    print("PASS desktop: drag/order, edit, keyboard, shared state, MIDI download, mix drag+undo, stereo audio RMS, mute, shared stopped playhead, strip audition, MIDI scope, quantized launch status and stop cancellation; no HTTP or page errors")

def phone(browser):
    ctx=browser.new_context(viewport={"width":390,"height":844},is_mobile=True,has_touch=True,device_scale_factor=1)
    p=ctx.new_page(); errors=[];p.on("pageerror",lambda e:errors.append(str(e)))
    p.goto(opt.entry.resolve().as_uri())
    for mode in ["cut","field","cue"]:
        p.locator(f'nav [data-view="{mode}"]').tap()
        shot(p,"phone-"+mode)
        assert p.evaluate("document.documentElement.scrollWidth===innerWidth")
        expect(p.get_by_role("button", name="Export score MIDI", exact=True)).to_be_visible()
        expect(p.locator("#midi-scope")).to_be_visible()
    p.locator('nav [data-view="cut"]').tap()
    p.locator('[data-key="pg1"]').tap();cell=p.locator('[data-key="n-0-15"]')
    expect(cell).to_be_visible();assert cell.bounding_box()["width"]>=24
    cell.tap();expect(cell).to_have_attribute("data-val","1")
    p.locator('[data-key="move1"]').tap();expect(p.locator('[data-key="edit-0"]')).to_have_attribute("aria-label","Edit Wake, section 2")
    p.locator('nav [data-view="field"]').tap()
    p.locator('[data-key="pick3"]').tap();expect(p.locator(".voice-title h2")).to_have_text("Glass")
    n=p.locator('[data-key="source-3"]').bounding_box();x=n["x"]+n["width"]/2;y=n["y"]+n["height"]/2
    client=ctx.new_cdp_session(p)
    for typ,pts in [("touchStart",[{"x":x,"y":y}]),("touchMove",[{"x":x-35,"y":y+20}]),("touchEnd",[])]:
        client.send("Input.dispatchTouchEvent",{"type":typ,"touchPoints":pts})
    assert int(p.locator("#f-pan").input_value())<59
    p.locator('nav [data-view="cue"]').tap();p.locator('[data-key="cue2"]').tap();expect(p.locator(".air-type h2")).to_have_text("Fold")
    for mode in ["cut","field","cue"]:
        p.set_viewport_size({"width":320,"height":640}); p.locator(f'nav [data-view="{mode}"]').tap()
        assert p.evaluate("document.documentElement.scrollWidth===innerWidth")
    assert not errors,errors
    ctx.close()
    print("PASS phone: all three layouts at 390/320px, note paging, touch reorder buttons, touch stereo drag, cue selection; no horizontal overflow or page errors")

with sync_playwright() as pw:
    br=pw.chromium.launch(executable_path=opt.browser,headless=True)
    print("Chromium",br.version)
    desktop(br);phone(br);br.close()
