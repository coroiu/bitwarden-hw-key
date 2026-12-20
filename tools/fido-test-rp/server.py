#!/usr/bin/env python3
"""A local WebAuthn relying party for trying the security key from a browser.

    tools/fido-harness/.venv/bin/python tools/fido-test-rp/server.py
    adb reverse tcp:8000 tcp:8000     # for Chrome on an attached Android phone

then open http://localhost:8000 (the name matters: the RP ID is "localhost",
which browsers treat as a secure context without HTTPS). Credentials (public
keys only) are kept in a JSON file. Test tool: no accounts, no sessions, loopback
only. Needs the harness venv for python-fido2.
"""

import argparse
import json
import secrets
import socketserver
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path

from fido2.attestation import PackedAttestation
from fido2.server import Fido2Server, reject_cross_origin
from fido2.utils import websafe_decode, websafe_encode
from fido2.webauthn import (
    AttestedCredentialData,
    PublicKeyCredentialRpEntity,
    PublicKeyCredentialUserEntity,
)

HERE = Path(__file__).resolve().parent
DEFAULT_DB = HERE.parents[1] / "target" / "fido-test-rp" / "credentials.json"


def verify_attestation(attestation_object, client_data_hash):
    # A browser may replace the statement with "none" if it wants to.
    if attestation_object.fmt == "packed":
        PackedAttestation().verify(
            attestation_object.att_stmt, attestation_object.auth_data, client_data_hash
        )


class RelyingParty:
    def __init__(self, database):
        self.database = Path(database)
        self.database.parent.mkdir(parents=True, exist_ok=True)
        self.users = {}
        if self.database.exists():
            self.users = json.loads(self.database.read_text())["users"]
        self.server = Fido2Server(
            PublicKeyCredentialRpEntity(id="localhost", name="FIDO test RP"),
            attestation="direct",
            verify_attestation=verify_attestation,
            verify_top_origin=reject_cross_origin,
        )
        # session -> (ceremony state, username)
        self.sessions = {}

    def credentials(self, username):
        users = [self.users.get(username, {})] if username else self.users.values()
        return [
            AttestedCredentialData(websafe_decode(c))
            for user in users
            for c in user.get("credentials", [])
        ]

    def open_session(self, options, state, username):
        session = secrets.token_hex(16)
        self.sessions[session] = (state, username)
        return {"session": session, "options": dict(options)}

    def register_begin(self, body):
        username = body["username"].strip()
        if not username:
            raise ValueError("a user name is required")
        user_id = self.users.get(username, {}).get("id") or websafe_encode(secrets.token_bytes(16))
        options, state = self.server.register_begin(
            PublicKeyCredentialUserEntity(
                id=websafe_decode(user_id), name=username, display_name=username
            ),
            credentials=self.credentials(username),
            resident_key_requirement=body.get("residentKey", "preferred"),
            user_verification=body.get("uv", "discouraged"),
        )
        return self.open_session(options, (state, user_id), username)

    def register_complete(self, body):
        (state, user_id), username = self.sessions.pop(body["session"])
        auth_data = self.server.register_complete(state, body["credential"])
        user = self.users.setdefault(username, {"id": user_id, "credentials": []})
        user["credentials"].append(websafe_encode(auth_data.credential_data))
        self.database.write_text(json.dumps({"users": self.users}, indent=2))
        return {"username": username, "userVerified": auth_data.is_user_verified()}

    def auth_begin(self, body):
        """An empty user name asks for a discoverable credential."""
        username = body.get("username", "").strip()
        allow = self.credentials(username) if username else None
        if username and not allow:
            raise ValueError(f"nothing registered for {username}")
        options, state = self.server.authenticate_begin(
            allow, user_verification=body.get("uv", "discouraged")
        )
        return self.open_session(options, state, username)

    def auth_complete(self, body):
        state, username = self.sessions.pop(body["session"])
        response = body["credential"]
        used = self.server.authenticate_complete(state, self.credentials(username), response)
        owner = next(
            name for name, user in self.users.items()
            if websafe_encode(used) in user["credentials"]
        )
        flags = websafe_decode(response["response"]["authenticatorData"])[32]
        return {"username": owner, "userVerified": bool(flags & 0x04)}


class LoopbackServer(HTTPServer):
    def server_bind(self):
        # HTTPServer also looks up the host's name, which can take half a
        # minute on macOS.
        socketserver.TCPServer.server_bind(self)
        self.server_name, self.server_port = "localhost", self.server_address[1]


def handler(party):
    routes = {
        "/register/begin": party.register_begin,
        "/register/complete": party.register_complete,
        "/auth/begin": party.auth_begin,
        "/auth/complete": party.auth_complete,
    }

    class Handler(BaseHTTPRequestHandler):
        def reply(self, status, data, content_type="application/json"):
            self.send_response(status)
            self.send_header("Content-Type", content_type)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def this_machine(self):
            host = self.headers.get("Host", "").rsplit(":", 1)[0]
            return host in ("localhost", "127.0.0.1")

        def do_GET(self):
            if not self.this_machine() or self.path != "/":
                return self.reply(404, b"{}")
            self.reply(200, (HERE / "index.html").read_bytes(), "text/html; charset=utf-8")

        def do_POST(self):
            route = routes.get(self.path)
            # Another site cannot send JSON without a preflight, which fails.
            if not (route and self.this_machine()
                    and self.headers.get("Content-Type") == "application/json"):
                return self.reply(404, b"{}")
            try:
                body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                status, result = 200, route(body)
            except Exception as error:
                status, result = 400, {"error": f"{type(error).__name__}: {error}"}
            self.reply(status, json.dumps(result).encode())

    return Handler


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--port", type=int, default=8000, help="0 picks a free one")
    parser.add_argument("--db", default=DEFAULT_DB, help="where credentials are kept")
    args = parser.parse_args()

    party = RelyingParty(args.db)
    server = LoopbackServer(("127.0.0.1", args.port), handler(party))
    port = server.server_port
    print(f"Test RP on http://localhost:{port}", flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
