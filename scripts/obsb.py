"""Build into Cargo's target tree. Run production only from versioned snapshots."""

import argparse
from datetime import datetime
import os
import sys
from pathlib import Path
import re
import shutil
import signal
import subprocess
import tempfile
import threading
import urllib.request


ROOT = Path(__file__).resolve().parents[1]
DEV = ROOT / "development"
PROD = ROOT / "production"
RELEASES = PROD / "releases"
CURRENT = PROD / "current.txt"
TARGET = ROOT / "target"
EXE = "obsb.exe" if os.name == "nt" else "obsb"
PAGES = ("account", "dashboard", "about", "admindashboard")


def cargo(command, *args):
    subprocess.run(
        ["cargo", command, "--locked", "--target-dir", TARGET, *args],
        cwd=ROOT, check=True,
    )


def config(directory):
    path = directory / "obsb.toml"
    if not path.exists():
        directory.mkdir(exist_ok=True)
        template = "development.toml" if directory == DEV else "obsb.example.toml"
        with path.open("xb") as output:
            output.write((DEV / "examples" / template).read_bytes())
    return path


def assets():
    yield "/", "home/index.html"
    for name in ("home/style.css", "assets/ui.js", "assets/ui.css"):
        yield "/" + name, name
    for page in PAGES:
        for name in ("index.html", "app.js", "style.css"):
            url = "" if name == "index.html" else name
            yield f"/{page}/{url}", f"{page}/{name}"


def verify(release):
    """Use a loopback port and disposable databases, even on a production host."""
    with tempfile.TemporaryDirectory() as tmp:
        settings = Path(tmp) / "obsb.toml"
        settings.write_text(
            'listen = "127.0.0.1:0"\ndatabase = "test.sqlite3"\n'
            'training_feedback_database = "feedback.sqlite3"\n[admin.totp]\n[oauth]\n',
            encoding="utf-8",
        )
        with subprocess.Popen(
            [release / EXE, "--config", settings], cwd=tmp, stdout=subprocess.PIPE,
            env={k: v for k, v in os.environ.items() if not k.startswith("SB_")},
        ) as server:
            deadline = threading.Timer(30, server.kill)
            deadline.start()
            try:
                address = re.match(rb"Listening on (http://127\.0\.0\.1:\d+) ", server.stdout.readline())
                if not address:
                    raise RuntimeError("Release did not start")
                base = address[1].decode("ascii")
                http = urllib.request.build_opener(urllib.request.ProxyHandler({}))
                for url, name in assets():
                    with http.open(base + url, timeout=5) as response:
                        if response.read() != (release / "frontend" / name).read_bytes():
                            raise RuntimeError(f"Unexpected asset at {url}")
                for url in ("/dashboard/queue", "/account/session", "/admindashboard/session"):
                    with http.open(base + url, timeout=5) as response:
                        response.read()
            finally:
                deadline.cancel()
                server.terminate()
                server.wait()


def version_path(version):
    if not re.fullmatch(r"\d{8}-\d{6}-\d{6}", version):
        raise ValueError("Invalid release ID")
    path = RELEASES / version
    if not (path / EXE).is_file():
        raise FileNotFoundError(path / EXE)
    return path


def select(version):
    # Readers see either the old complete ID or the new one.
    with tempfile.NamedTemporaryFile(dir=PROD, delete=False) as output:
        output.write((version + "\n").encode("ascii"))
    pointer = Path(output.name)
    try:
        pointer.replace(CURRENT)
    finally:
        pointer.unlink(missing_ok=True)
    print(f"Selected for next start: {version}")


def publish():
    cargo("test", "--release", "--workspace")
    cargo("build", "--release", "-p", "obsb")
    RELEASES.mkdir(parents=True, exist_ok=True)
    version = datetime.now().strftime("%Y%m%d-%H%M%S-%f")
    with tempfile.TemporaryDirectory(dir=RELEASES) as tmp:
        stage = Path(tmp) / version
        stage.mkdir()
        shutil.copy2(TARGET / "release" / EXE, stage / EXE)
        for _, name in assets():
            dest = stage / "frontend" / name
            dest.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(DEV / "frontend" / name, dest)
        verify(stage)
        stage.rename(RELEASES / version)
    select(version)


def main():
    parser = argparse.ArgumentParser()
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("publish", help="Build, test and stage a release for the next start")
    commands.add_parser("use", help="Select an existing release").add_argument("version")
    commands.add_parser("start", help="Start the selected production release")
    commands.add_parser("dev", help="Run the development service")
    commands.add_parser("admin", help="Run a production admin command").add_argument(
        "args", nargs=argparse.REMAINDER
    )
    args = parser.parse_args()
    if args.command == "publish":
        publish()
        return
    if args.command == "use":
        verify(version_path(args.version))
        select(args.version)
        return
    if args.command == "dev":
        cargo("build", "-p", "obsb")
        binary, directory = TARGET / "debug" / EXE, DEV
    else:
        if not CURRENT.is_file():
            parser.error("Run publish before starting production")
        binary = version_path(CURRENT.read_text(encoding="ascii").strip()) / EXE
        directory = PROD
    command = [binary, "--config", config(directory)]
    if args.command == "admin":
        command.extend(["admin", *args.args])
    # Windows delivers Ctrl+C to both console processes. Let the server drain
    # active requests before the launcher returns to the shell.
    environment = os.environ.copy()
    environment.setdefault("SB_PYTHON", sys.executable)
    with subprocess.Popen(command, env=environment) as server:
        signal.signal(signal.SIGINT, signal.SIG_IGN)
        raise SystemExit(server.wait())


if __name__ == "__main__":
    main()
