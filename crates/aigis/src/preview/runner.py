"""Bridge one inherited Unix listener into this preview's private network namespace."""
import asyncio
import json
import os
import runpy
import socket
import subprocess
import sys


async def pump(reader, writer):
    try:
        while data := await reader.read(65536):
            writer.write(data)
            await writer.drain()
    finally:
        writer.close()


async def bridge(reader, writer):
    try:
        upstream, target = await asyncio.open_connection("127.0.0.1", 4173)
        await asyncio.gather(pump(reader, target), pump(upstream, writer))
    except OSError:
        writer.close()


async def main():
    listener = socket.socket(fileno=0)
    config = json.loads(os.environ.pop("CHOBITS_LAUNCH"))
    plugin = runpy.run_path("/plugin/launch.py")
    command = plugin["command"](config["inputs"], config["origin"], 4173)
    # The application never inherits the gateway listener or readiness pipe.
    child = subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=sys.stderr)
    while child.poll() is None:
        try:
            _, probe = await asyncio.open_connection("127.0.0.1", 4173)
            probe.close()
            break
        except OSError:
            await asyncio.sleep(0.1)
    else:
        sys.exit(1)
    server = await asyncio.start_unix_server(bridge, sock=listener)
    async with server:
        fragment = plugin["fragment"]() if "fragment" in plugin else ""
        print(json.dumps(fragment), flush=True)
        await asyncio.to_thread(child.wait)


asyncio.run(main())
