"""Browser test wallet for a deduce mint.

The wallet runs in the page (static/cashu.js) and keeps its tokens in
localStorage. This server only serves the page, forwards requests to the mint
so the page stays same-origin, and counts prompt tokens with the model's own
tokenizer through a local llama-server.

    pip install flask
    python examples/browser-wallet/app.py
    open http://127.0.0.1:5001

Environment:
    DEDUCE_MINT_URL    the mint (default http://127.0.0.1:3338)
    DEDUCE_LLAMA_URL   llama-server serving the same model, used to count
                       prompt tokens (default http://127.0.0.1:8080)
    PORT               port to listen on (default 5001)
"""

import json
import os
import urllib.error
import urllib.request

from flask import Flask, Response, jsonify, request, send_from_directory

MINT_URL = os.environ.get("DEDUCE_MINT_URL", "http://127.0.0.1:3338").rstrip("/")
LLAMA_URL = os.environ.get("DEDUCE_LLAMA_URL", "http://127.0.0.1:8080").rstrip("/")

STATIC = os.path.join(os.path.dirname(os.path.abspath(__file__)), "static")
app = Flask(__name__, static_folder=STATIC, static_url_path="/static")
# Flask caches static files for 12 hours by default; edits should show on reload.
app.config["SEND_FILE_MAX_AGE_DEFAULT"] = 0


def fetch(url, body=None, timeout=300):
    """GET, or POST `body` as JSON. Returns (status, bytes, content type)."""
    req = urllib.request.Request(url)
    data = None
    if body is not None:
        data = body if isinstance(body, bytes) else json.dumps(body).encode()
        req.add_header("Content-Type", "application/json")
    try:
        with urllib.request.urlopen(req, data=data, timeout=timeout) as r:
            return r.status, r.read(), r.headers.get("Content-Type", "application/json")
    except urllib.error.HTTPError as e:
        return e.code, e.read(), e.headers.get("Content-Type", "text/plain")
    except (urllib.error.URLError, OSError) as e:
        return 502, "cannot reach {}: {}".format(url, e).encode(), "text/plain"


@app.route("/")
def index():
    return send_from_directory(STATIC, "index.html")


@app.route("/config")
def config():
    return jsonify(mint_url=MINT_URL)


@app.route("/mint/<path:path>", methods=["GET", "POST"])
def mint(path):
    """Forward to the mint unchanged."""
    body = request.get_data() if request.method == "POST" else None
    status, data, ctype = fetch("{}/{}".format(MINT_URL, path), body)
    return Response(data, status=status, content_type=ctype)


@app.route("/count", methods=["POST"])
def count():
    """Prompt tokens for a chat, as the model will count them: render the
    chat template, then tokenize."""
    messages = request.get_json(force=True)["messages"]
    status, data, _ = fetch(LLAMA_URL + "/apply-template", {"messages": messages})
    if status != 200:
        return Response(data, status=502, content_type="text/plain")
    prompt = json.loads(data.decode())["prompt"]
    status, data, _ = fetch(LLAMA_URL + "/tokenize", {"content": prompt, "add_special": True, "parse_special": True})
    if status != 200:
        return Response(data, status=502, content_type="text/plain")
    return jsonify(tokens=len(json.loads(data.decode())["tokens"]))


if __name__ == "__main__":
    app.run(host="127.0.0.1", port=int(os.environ.get("PORT", "5001")), threaded=True)
