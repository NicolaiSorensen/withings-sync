"""Grant withings-sync read access to your Withings measurements, once, on your own PC.

    py deploy\\azure\\sign_in.py

Python 3.10+ standard library only (tkinter ships with the python.org installer). It:

1. asks for your Withings developer application's client id and client secret in two small
   dialogs (paste works there; the secret is masked);
2. starts a listener on http://localhost:8765/callback, then opens the Withings consent
   page in your browser, asking for scope `user.metrics` (weight and body composition);
3. when you allow access, Withings redirects the browser to that callback; the code in
   the redirect is exchanged for tokens at once (it is only valid for 30 seconds);
4. writes `session.json` in the current directory:

       {"refresh_token": "...", "access_token": "...", "access_expires_at": 0,
        "userid": 0, "client_id": "...", "client_secret": "..."}

   which `setup.ps1 -SeedFile session.json` hands to the ingester. Delete the file after.

Nothing secret is printed. Your Withings password is typed into Withings' own page only.

If your developer application's callback URL is not http://localhost:8765/callback, pass
the one you registered: `--redirect-uri <url>`. For a URL that is not on this PC (for
example the withings-mcp address + `/callback`), the browser lands on a page that does not
answer; copy the whole address from the address bar into the dialog that asks for it,
within 30 seconds.

The refresh token rolls on every refresh: once the ingester has used it, this file's
tokens are dead, and running this script again grants a new one.
"""

import argparse
import json
import secrets
import socket
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import webbrowser
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

AUTHORIZE = "https://account.withings.com/oauth2_user/authorize2"
TOKEN = "https://wbsapi.withings.net/v2/oauth2"
SCOPE = "user.metrics"
DEFAULT_REDIRECT = "http://localhost:8765/callback"


def ask(title: str, prompt: str, secret: bool = False) -> str:
    import tkinter
    from tkinter import simpledialog

    root = tkinter.Tk()
    root.withdraw()
    root.attributes("-topmost", True)
    try:
        value = simpledialog.askstring(title, prompt, show="*" if secret else None, parent=root)
    finally:
        root.destroy()
    return (value or "").strip()


def exchange(client_id: str, client_secret: str, code: str, redirect_uri: str) -> dict:
    """Trade the authorization code for tokens. Raises RuntimeError without any secret."""
    form = urllib.parse.urlencode(
        {
            "action": "requesttoken",
            "grant_type": "authorization_code",
            "client_id": client_id,
            "client_secret": client_secret,
            "code": code,
            "redirect_uri": redirect_uri,
        }
    ).encode()
    request = urllib.request.Request(TOKEN, data=form, method="POST")
    try:
        with urllib.request.urlopen(request, timeout=30) as response:
            answer = json.load(response)
    except (urllib.error.URLError, ValueError) as error:
        raise RuntimeError(f"the token request failed: {error.__class__.__name__}") from None
    if answer.get("status") != 0:
        raise RuntimeError(
            f"Withings refused the code (status {answer.get('status')}: {answer.get('error', 'no reason given')})"
        )
    body = answer.get("body") or {}
    if not body.get("refresh_token") or not body.get("access_token"):
        raise RuntimeError("Withings answered without tokens")
    return body


class Result:
    def __init__(self) -> None:
        self.done = threading.Event()
        self.query: dict | None = None


def make_handler(path: str, result: Result):
    class Handler(BaseHTTPRequestHandler):
        def do_GET(self) -> None:  # noqa: N802 (http.server's name)
            url = urllib.parse.urlsplit(self.path)
            if url.path != path:
                self.send_error(404)
                return
            result.query = dict(urllib.parse.parse_qsl(url.query))
            result.done.set()
            # Wait for the exchange so the page can say how it went.
            for _ in range(60):
                if hasattr(result, "message"):
                    break
                time.sleep(0.5)
            message = getattr(result, "message", "Working on it; see the console.")
            page = f"<!doctype html><meta charset=utf-8><title>withings-sync</title><p>{message}</p>"
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.end_headers()
            self.wfile.write(page.encode())

        def log_message(self, *args) -> None:  # the query carries the code: never log it
            pass

    return Handler


def listen(redirect: urllib.parse.SplitResult, result: Result) -> list[ThreadingHTTPServer]:
    """Listen on the loopback addresses only, IPv4 and (when there is one) IPv6."""
    handler = make_handler(redirect.path or "/", result)
    port = redirect.port or 80
    servers = [ThreadingHTTPServer(("127.0.0.1", port), handler)]

    class V6(ThreadingHTTPServer):
        address_family = socket.AF_INET6

    try:
        servers.append(V6(("::1", port), handler))
    except OSError:
        pass
    for server in servers:
        threading.Thread(target=server.serve_forever, daemon=True).start()
    return servers


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--redirect-uri", default=DEFAULT_REDIRECT,
                        help="the callback URL registered on your developer application")
    parser.add_argument("--out", default="session.json", type=Path)
    args = parser.parse_args()
    redirect = urllib.parse.urlsplit(args.redirect_uri)
    local = redirect.scheme == "http" and redirect.hostname in ("localhost", "127.0.0.1", "::1")

    client_id = ask("Withings sign-in", "Client ID of your Withings developer application:")
    if not client_id:
        print("no client id given", file=sys.stderr)
        return 1
    client_secret = ask("Withings sign-in", "Client Secret (Consumer Secret):", secret=True)
    if not client_secret:
        print("no client secret given", file=sys.stderr)
        return 1

    state = secrets.token_urlsafe(24)
    url = AUTHORIZE + "?" + urllib.parse.urlencode(
        {
            "response_type": "code",
            "client_id": client_id,
            "scope": SCOPE,
            "redirect_uri": args.redirect_uri,
            "state": state,
        }
    )
    result = Result()
    servers = []
    if local:
        try:
            servers = listen(redirect, result)
        except OSError as error:
            print(f"cannot listen on {args.redirect_uri}: {error}", file=sys.stderr)
            return 1
    print("Opening the Withings consent page in your browser; sign in there and allow access.")
    webbrowser.open(url)

    try:
        if local:
            if not result.done.wait(timeout=600):
                print("no answer from the browser within 10 minutes", file=sys.stderr)
                return 1
            query = result.query or {}
        else:
            pasted = ask("Withings sign-in", "After allowing access, paste the whole address from "
                         "the browser's address bar here (within 30 seconds):")
            query = dict(urllib.parse.parse_qsl(urllib.parse.urlsplit(pasted).query))

        def finish(message: str, code: int) -> int:
            result.message = message
            print(message, file=sys.stderr if code else sys.stdout)
            time.sleep(1)
            return code

        if query.get("error"):
            return finish(f"Withings did not grant access: {query.get('error')}", 1)
        if query.get("state") != state:
            return finish("the answer's state does not match this sign-in; start again", 1)
        if not query.get("code"):
            return finish("the answer carries no code; start again", 1)
        try:
            body = exchange(client_id, client_secret, query["code"], args.redirect_uri)
        except RuntimeError as error:
            return finish(str(error), 1)

        userid = body.get("userid")
        session = {
            "refresh_token": body["refresh_token"],
            "access_token": body["access_token"],
            "access_expires_at": int(time.time()) + int(body.get("expires_in") or 10800),
            "userid": int(userid) if str(userid).isdigit() else None,
            "client_id": client_id,
            "client_secret": client_secret,
        }
        args.out.write_text(json.dumps(session), encoding="utf-8")
        return finish(
            f"Done: wrote {args.out.resolve()} for Withings user {session['userid']} "
            f"(scope {body.get('scope', SCOPE)}). Next: setup.ps1 -SeedFile {args.out}. "
            "You can close this tab.",
            0,
        )
    finally:
        for server in servers:
            server.shutdown()


if __name__ == "__main__":
    sys.exit(main())
