import os
from urllib.parse import urlsplit


def command(inputs, origin, port):
    os.chdir(inputs["directory"])
    os.environ["PORT"] = str(port)
    os.environ["__VITE_ADDITIONAL_SERVER_ALLOWED_HOSTS"] = urlsplit(origin).hostname
    return ["/bin/sh", "-c", inputs["command"]]
