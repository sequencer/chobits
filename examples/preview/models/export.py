"""Recreate the offline viewer fixture from an Offshape scene revision."""
import gzip
import json
from pathlib import Path
import sys

revision = Path(sys.argv[1])
payload = {key: json.loads((revision / f"{key}.json").read_text())
           for key in ("scene", "topology", "report")}
report = payload["report"]
assert report["valid"] and report["model_name"] == "plate.py"
for key in ("updated_at", "model_path"):
    report.pop(key, None)
payload.update(mode="offline", model_name="plate.py", rev=1,
               views_svg=(revision / "views.svg").read_text())
Path(__file__).with_name("plate.json.gz").write_bytes(
    gzip.compress(json.dumps(payload, separators=(",", ":")).encode(), mtime=0)
)
