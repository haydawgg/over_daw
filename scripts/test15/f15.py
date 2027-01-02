# frames for the installed build: linked copies, MIDI takes, versions A and B, save
import json,sys
out=sys.argv[1]; F=[]
def idle(n=4): F.extend({} for _ in range(n))
def click(t): F.extend([{"target":t},{"target":t,"left":True},{"target":t}]); idle(5)
def key(k,**e): F.append({"key":k,**e}); idle(3)
def goto(b): key("G",cmd=True); F.append({"text":str(b)}); idle(2); key("Enter")
def note(k): F.append({"key":k,"pressed":True}); F.append({"advance_ticks":400}); F.append({"key":k,"pressed":False}); F.append({"advance_ticks":200})
idle(14)
click("4-Bar Synth Groove"); key("D",alt=True); key("D",alt=True)
key("T",cmd=True); idle(6)
key("K",cmd=True); F.append({"text":"toggle piano keyboard"}); idle(3); key("Enter"); idle(5)
click("Computer Keys")
key("Slash")
for keys in ("ASDF","KJHG"):
    goto(2); key("R"); F.append({"advance_ticks":240})
    for k in keys: note(k)
    key("Home"); idle(6)
def rclick(t): F.extend([{"target":t},{"target":t,"right":True},{"target":t}]); idle(6)
P={"x":880,"y":345}; F.extend([P,{**P,"right":True},P]); idle(6); click("Take Versions"); idle(4); click("Save as Version A"); idle(6)
key("K",cmd=True); F.append({"text":"save as"}); idle(4); F.append({"target":"Run Save As…"}); key("Enter",pick=out+"/f15.overdaw.json"); F.append({"wait":True}); idle(6)
key("Q",cmd=True)
json.dump(F,open(out+"/f15.json","w"))
