#!/usr/bin/env python3
"""Use private temporary trust anchors; never change the system trust store."""
import contextlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import ssl
import subprocess
import sys
from tempfile import TemporaryDirectory
import threading
import urllib.error
import urllib.request

from sync_smoke import call, fresh, server, server_apps, token


def ephemeral_pki(d):
    root, wrong_root = d / "trusted.pem", d / "untrusted.pem"
    ca_key, wrong_key = d / "trusted.key", d / "untrusted.key"
    key, csr, cert = d / "server.key", d / "server.csr", d / "server.pem"
    conf = d / "leaf.ext"
    def openssl(*args):
        subprocess.run(["openssl", *map(str, args)], check=True, capture_output=True, timeout=15)
    for r, k, cn in ((root, ca_key, "Private fixture CA"), (wrong_root, wrong_key, "Other fixture CA")):
        openssl(
            "req", "-x509", "-newkey", "rsa:2048", "-sha256", "-nodes", "-days", "2",
            "-subj", "/CN=" + cn, "-addext", "basicConstraints=critical,CA:TRUE",
            "-addext", "keyUsage=critical,keyCertSign,cRLSign", "-keyout", k, "-out", r,
        )
    openssl("req", "-new", "-newkey", "rsa:2048", "-nodes", "-subj", "/CN=localhost", "-keyout", key, "-out", csr)
    conf.write_text(
        "basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature,keyEncipherment\n"
        "extendedKeyUsage=serverAuth\nsubjectAltName=DNS:localhost\n",
    )
    openssl(
        "x509", "-req", "-in", csr, "-CA", root, "-CAkey", ca_key, "-set_serial", "1",
        "-days", "2", "-sha256", "-extfile", conf, "-out", cert,
    )
    return root, wrong_root, cert, key


@contextlib.contextmanager
def https_front(backend, cert, key, redirect_post=None, sink=False, on_reply=None, bind_port=0):
    received = []
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    class Handler(BaseHTTPRequestHandler):
        def route(self):
            received.append(self.command)
            if sink:
                self.send_response(404)
                self.end_headers()
                return
            assert self.path.startswith("/v1/")
            payload = None
            if self.command == "POST":
                payload = self.rfile.read(int(self.headers["Content-Length"]))
                if redirect_post is not None:
                    self.send_response(307)
                    self.send_header("Location", redirect_post)
                    self.send_header("Content-Length", "0")
                    self.end_headers()
                    return
            req = urllib.request.Request(
                backend.removesuffix("/v1") + self.path, data=payload,
                headers={k: self.headers[k] for k in ("Authorization", "Content-Type", "DayVector-Capabilities") if k in self.headers},
            )
            try:
                response = opener.open(req, timeout=6)
            except urllib.error.HTTPError as error:
                response = error
            with response:
                data = response.read()
                if on_reply is not None and on_reply(self.path, payload, response.status):
                    self.close_connection = True
                    return
                self.send_response(response.status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)
        do_GET = route
        do_POST = route
        def log_message(self, *_):
            pass

    with ThreadingHTTPServer(("127.0.0.1", bind_port), Handler) as httpd:
        ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        ctx.minimum_version = ssl.TLSVersion.TLSv1_2
        ctx.load_cert_chain(cert, key)
        httpd.socket = ctx.wrap_socket(httpd.socket, server_side=True)
        worker = threading.Thread(target=httpd.serve_forever, daemon=True)
        worker.start()
        try:
            yield f"https://localhost:{httpd.server_port}", received
        finally:
            httpd.shutdown()
            worker.join(timeout=10)


def test(client, backend, d):
    trusted, untrusted, cert, key = ephemeral_pki(d)
    db = d / "client.sqlite3"
    remote = d / "server.sqlite3"
    auth = token(backend, remote, "replica")
    protected = d / "replica.token"
    protected.touch(mode=0o600)
    protected.write_text(auth)

    def app(*args, body=None, success=True, env=None):
        run = subprocess.run([str(client), *map(str, args)], input=json.dumps(body) if body else None,
                             capture_output=True, timeout=20, text=True, env=env)
        a = run.stdout + run.stderr
        assert auth not in a
        assert (run.returncode == 0) == success, (args[0], a)
        return json.loads(run.stdout) if success else run.stderr

    first = fresh()
    app("enqueue", db, "-", body={"type": "create_inbox_task", "task_id": first, "title": "Проверка TLS"})
    unchanged = app("show", db)
    with server(backend, remote) as loopback:
        with https_front(loopback, cert, key, sink=True) as (sink, sink_calls):
            with https_front(loopback, cert, key) as (origin, requests):
                # WebPKI defaults don't trust the laboratory CA.
                assert "verified HTTPS" in app("sync-https", db, origin, protected, success=False)
                assert "verified HTTPS" in app("sync-https", db, origin, protected, untrusted, success=False)
                # Trusted key, wrong endpoint identity: leaf SAN is DNS localhost only.
                wrong_host = origin.replace("localhost", "127.0.0.1")
                assert "verified HTTPS" in app("sync-https", db, wrong_host, protected, trusted, success=False)
                assert "HTTPS origin" in app("sync-https", db, origin.replace("https:", "http:"), protected, trusted, success=False)
                assert unchanged == app("show", db) and requests == []
                assert call(loopback, "/changes", auth)["items"] == []

                proxy_env = {**os.environ, "HTTPS_PROXY": sink, "https_proxy": sink, "NO_PROXY": "", "no_proxy": ""}
                done = app("sync-https", db, origin, protected, trusted, env=proxy_env)
                assert done["acknowledged"] == 1 and done["pulled"] == 1
                assert "POST" in requests and sink_calls == []
                assert app("show", db)["cards"][0]["id"] == first

                second = fresh()
                app("enqueue", db, "-", body={"type": "create_inbox_task", "task_id": second, "title": "Не посылать на редирект"})
                with https_front(loopback, cert, key, redirect_post=sink+"/v1/commands") as (redirect, redirected):
                    refused = app("sync-https", db, redirect, protected, trusted, success=False)
                    assert "307" in refused and "POST" in redirected and sink_calls == []
                    assert len(call(loopback, "/changes", auth)["items"]) == 1
                    assert app("show", db)["outbox"][-1]["state"] == "pending"
                assert app("sync-https", db, origin, protected, trusted)["pulled"] == 1
                assert {task["id"] for task in app("show", db)["cards"]} == {first, second}
    print("OK: explicit CA TLS sync, root and hostname rejection, no HTTP fallback, proxies/HTTPS redirects never receive credentials")


if __name__ == "__main__":
    app_path = Path(sys.argv[1] if len(sys.argv) > 1 else "target/debug/dayvector-sync-client").resolve()
    service = Path(sys.argv[2] if len(sys.argv) > 2 else server_apps / "target/debug/dayvector-server").resolve()
    with TemporaryDirectory(prefix="dayvector-verified-tls-") as scratch:
        test(app_path, service, Path(scratch))
