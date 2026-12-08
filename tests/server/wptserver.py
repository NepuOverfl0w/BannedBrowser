#!/usr/bin/env python3
"""Run the pinned, unmodified wptserve (and WPT's pywebsocket3 WebSocket fixtures) for the
in-process Web API test runner.

Only the test transport is loopback HTTP. The runner supplies each request's
logical URL, so the original WPT fixture sees its requested origin and scheme.
This bridge does not claim to test TLS, browser CORS policy or network timing.
stdin EOF shuts down both the HTTP server and WPT's shared stash process.
"""
import logging
from pathlib import Path
import sys
from urllib.parse import urlsplit


def main():
    root = Path(sys.argv[1]).resolve()
    sys.path.insert(0, str(root / "tools" / "wptserve"))
    from wptserve.config import Config, ConfigBuilder
    from wptserve.server import Http1WebTestRequestHandler, WebTestHttpd
    from wptserve.stash import StashServer

    class Handler(Http1WebTestRequestHandler):
        # wptserve writes a response's head and body separately; with Nagle's
        # algorithm the body then waits for the client's delayed ACK (~40 ms on
        # Linux) on every reused connection, which made fixture-heavy tests run
        # into their harness timeout. Browsers' servers and clients send at once.
        disable_nagle_algorithm = True

        def finish_handling_h1(self, request_line_is_valid):
            logical = self.headers.get("X-BB-WPT-URL")
            if logical:
                try:
                    parts = urlsplit(logical)
                    port = parts.port
                except ValueError:
                    self.send_error(400, "Invalid logical WPT URL")
                    return
                if parts.scheme not in ("http", "https") or not parts.hostname:
                    self.send_error(400, "Invalid logical WPT URL")
                    return
                # Upstream substitutions read request.url_parts.port directly.
                # Browser URL serialization omits default ports; the bridge's
                # ephemeral physical port must not replace the logical 80/443.
                if port is None:
                    port = 443 if parts.scheme == "https" else 80
                    parts = parts._replace(netloc=f"{parts.netloc}:{port}")
                self.path = parts.geturl()
                self.scheme = parts.scheme
                del self.headers["X-BB-WPT-URL"]
            # The runner's cookies (its client can't send a Cookie header itself).
            cookie = self.headers.get("X-BB-WPT-Cookie")
            if cookie is not None:
                del self.headers["X-BB-WPT-Cookie"]
                del self.headers["Cookie"]
                self.headers["Cookie"] = cookie
            super().finish_handling_h1(request_line_is_valid)

    logger = logging.getLogger()
    logger.addHandler(logging.StreamHandler(sys.stderr))
    logger.setLevel(logging.ERROR)
    with ConfigBuilder(
        logger,
        browser_host="web-platform.test",
        alternate_hosts={"alt": "not-web-platform.test"},
        subdomains={"www", "www1", "www2", "天気の良い日", "élève"},
        check_subdomains=False,
        doc_root=str(root),
    ) as config:
        # Fixtures generate logical test URLs, not the bridge's ephemeral address.
        data = dict(config)
        data["ports"] = {"http": [8000, 8001], "https": [8443, 8444],
                         "https-public": [8443], "ws": [8888], "wss": [8889],
                         # Substituted by websockets/constants.sub.js; WebSockets over
                         # HTTP/2 and HTTP/3 aren't served (nothing listens there).
                         "h2": [9000], "websocket-h3-https": [11002]}
        # Handlers use both mapping and attribute access (e.g. all_domains and
        # logging). Passing a plain dict breaks substitutions and even error
        # reporting, leaving the client waiting for a response.
        config = Config(data)
        with StashServer():
            server = WebTestHttpd(
                host="127.0.0.1", port=0, handler_cls=Handler,
                doc_root=str(root), config=config,
            )
            server.start()
            # WPT's WebSocket fixtures (websockets/handlers/*_wsh.py) run on pywebsocket3,
            # as WPT's own serve.py runs them. The runner connects to it for the logical
            # ws: and wss: ports; like the HTTP bridge, it is plain loopback transport.
            ws_server = start_ws_server(root)
            try:
                print(server.port, ws_server.server_address[1], flush=True)
                sys.stdin.buffer.read()
            finally:
                ws_server.shutdown()
                ws_server.server_close()
                server.stop()


def start_ws_server(root):
    import threading
    try:
        from pywebsocket3 import standalone
    except (ImportError, AttributeError) as e:
        # pywebsocket3 4.0.2 subclasses http.server.CGIHTTPRequestHandler, which
        # Python 3.15 removed.
        raise SystemExit(
            f"cannot load pywebsocket3 ({e}): install tests/server/requirements.txt "
            "under Python 3.14 or older (PYTHON= picks the interpreter)")
    handlers = str(root / "websockets" / "handlers")
    opts, _ = standalone._parse_args_and_config(
        ["-H", "127.0.0.1", "-p", "0", "-d", handlers, "-w", handlers])
    opts.cgi_directories = []
    opts.is_executable_method = None
    ws_server = standalone.WebSocketServer(opts)
    thread = threading.Thread(target=ws_server.serve_forever, daemon=True)
    thread.start()
    return ws_server


if __name__ == "__main__":
    main()
