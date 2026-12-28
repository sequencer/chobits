import json
from pathlib import Path


def command(inputs, origin, port):
    args = ["offshape", "serve", "--port", str(port), "--strict-port",
            "--allow-origin", origin, "--watch-model" if inputs["watch"] else "--no-watch-model"]
    if inputs.get("model"):
        args.append("./" + inputs["model"])
    return args


def fragment():
    return "token=" + json.loads(Path(".offshape/session.json").read_text())["token"]
