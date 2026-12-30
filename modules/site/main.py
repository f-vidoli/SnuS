"""The website, as an output module. It serves static/ and uses the server's JSON API.
Delete this folder to run without a website."""
from pathlib import Path

from flask import send_from_directory

from server import Module, app

mod = Module("Website")
STATIC = Path(__file__).with_name("static")


@app.get("/")
@app.get("/<path:path>")
def website(path="index.html"):
    return send_from_directory(STATIC, path)
