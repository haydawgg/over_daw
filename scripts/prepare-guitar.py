"""Prepare becruily's noncommercial guitar separator for OverDAW.

Download becruily_guitar_8s.fp16.onnx from https://huggingface.co/leejsool/dsmuse-models
and pass its path and the OverDAW models directory to this script.
Run with uv run --with onnx==1.23.2 scripts/prepare-guitar.py INPUT MODELS_DIR
Commercial use requires a separate license from the original author.
https://huggingface.co/becruily/mel-band-roformer-guitar/discussions/9
"""
import argparse
import hashlib
from pathlib import Path

import numpy as np
import onnx
from onnx import numpy_helper

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("input", type=Path)
parser.add_argument("models_dir", type=Path)
args = parser.parse_args()
raw = args.input.read_bytes()
if hashlib.sha256(raw).hexdigest() != "50f97bb31aa93522aa38e121a8f065c9c47d0a837accadb3eb393d8c750303ab":
    parser.error("Expected the verified 8-second DSmuse guitar ONNX export")

# The fixed export embeds the time axis in reshape targets, rotary
# positions and scatter indices. Shorten these together, leaving all
# learned weights unchanged. Attention memory scales quadratically.
model = onnx.load_from_string(raw)
graph = model.graph
for port in [*graph.input, *graph.output]:
    port.type.tensor_type.shape.dim[3].dim_value = 201
for node in graph.node:
    if node.op_type != "Constant":
        continue
    tensor = node.attribute[0].t
    x = numpy_helper.to_array(tensor)
    if 801 in x.shape:
        x = np.take(x, range(201), axis=x.shape.index(801))
    elif x.dtype == np.int64 and x.size < 30 and np.any(x == 801):
        x = np.where(x == 801, 201, x)
    else:
        continue
    tensor.CopyFrom(numpy_helper.from_array(x, name=tensor.name))
del graph.value_info[:]
onnx.checker.check_model(model)
data = model.SerializeToString()
if hashlib.sha256(data).hexdigest() != "ebcfc331ccef6550ab31032dc484bec76441477e26d16d28ce84ff14546ddcec":
    parser.error("Unexpected graph digest. Use the pinned ONNX version.")
args.models_dir.mkdir(parents=True, exist_ok=True)
path = args.models_dir / "becruily_guitar_2s.onnx"
path.write_bytes(data)
print(path)
