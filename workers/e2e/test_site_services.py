"""Exercise the installed site binaries without in-process service fixtures."""
from collections.abc import Callable
import hashlib
import json

import pytest

from conftest import LiveSite, _http_origin_request


@pytest.mark.parametrize("offline", ["workspace", "share"], ids=["aigis", "babylon"])
def test_core_and_other_service_survive_outage(
    start_live_site: Callable[[str, str], LiveSite], offline: str,
) -> None:
    site = start_live_site("independent-site", "worker-credential")
    proc = site.workspace_proc if offline == "workspace" else site.share_proc
    assert proc is not None
    proc.terminate()
    proc.wait(timeout=10)
    site.wait_for(
        f"core detects {offline} outage",
        lambda: site.worker_api("GET", "/readyz")[offline] == "unavailable",
    )
    ready = site.worker_api("GET", "/readyz")
    assert ready["ready"] and ready["status"] == "degraded"
    thread_id = site.create_thread("Separate services", "Core remains available.")["id"]
    path = f"/fed/v1/threads/{thread_id}/files/sample.txt"
    # The core gateway must never start serving the data paths itself.
    for route in (path, "/fed/v1/blobs"):
        assert site.raw_api("GET", route)[0] == 404

    data = b"independent service"
    if offline == "workspace":
        assert ready["share"] == "ok"
        manifest = site.upload_blob("sample.txt", data, thread_id=thread_id)
        site.create_post(thread_id, "Attached.", attachments=[manifest])
        blob = "/fed/v1/blobs/" + manifest["sha256"]
        grant = site.request_studio_grant("share", "GET", blob, thread_id=thread_id)
        assert grant["shareOrigin"] == site.share_origin
        assert site.share_raw_api("GET", blob, token=grant["grant"]) == (200, data)
    else:
        assert ready["workspace"] == "ok"
        intent = {"size_bytes": len(data), "sha256": hashlib.sha256(data).hexdigest(), "ifNoneMatch": "*"}
        grant = site.request_studio_grant("workspace", "PUT", path, thread_id=thread_id, intent=intent)
        assert grant["workspaceOrigin"] == site.workspace_origin
        headers = {"Authorization": "Bearer " + grant["grant"],
                   "Content-Type": "application/octet-stream", "If-None-Match": "*"}
        status, raw, _ = _http_origin_request(site.workspace_origin, "PUT", path, data, headers)
        assert status == 201, raw
        grant = site.request_studio_grant("workspace", "GET", path, thread_id=thread_id)
        status, raw, _ = _http_origin_request(
            site.workspace_origin, "GET", path, headers={"Authorization": "Bearer " + grant["grant"]},
        )
        assert status == 200 and json.loads(raw)["content"] == data.decode()
