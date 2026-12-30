import argparse
import json
import os
import shlex
import shutil
import subprocess
import tempfile
import time
from contextlib import contextmanager
from pathlib import Path


SIZES = {"desktop": (1280, 860), "phone": (390, 844)}


def executable(name):
    path = shutil.which(os.path.expanduser(name))
    if not path:
        raise argparse.ArgumentTypeError(f"executable not found: {name}")
    return os.path.abspath(path)


def arguments(parser):
    parser.add_argument("tern", nargs="?", type=executable, default="tern")
    parser.add_argument("frontend", nargs="?", type=executable, default=os.getenv("EUKHE_TERN_BIN", "eukhe-tern"))
    parser.add_argument("backend", nargs="?", type=executable, default=os.getenv("EUKHE_BIN", "eukhe"))
    return parser.parse_args()


def tool(thinking, script):
    return {
        "content": [
            {"type": "thinking", "thinking": thinking},
            {"type": "toolCall", "id": "call-1", "name": "bash", "arguments": {"script": script}},
        ],
        "stopReason": "toolUse",
    }


def reply(text):
    return {"content": [{"type": "text", "text": text}]}


class Pane:
    def __init__(self, server, trace, size, host):
        self.server = server
        self.trace = trace
        self.size = size
        self.host = host

    def ctl(self, *command):
        result = subprocess.run(
            [self.server.args[0], "ctl", "--control", "tern.sock", *command],
            **self.host, stdout=subprocess.PIPE, timeout=25,
        )
        if not result.stdout:
            result.check_returncode()
        response = json.loads(result.stdout)
        if not response["ok"]:
            raise RuntimeError(f"tern {command[0]}: {response['error']}")
        return response

    def wait_rpc(self, *events):
        pending = set(events)
        deadline = time.monotonic() + 15
        while pending:
            if self.server.poll() is not None:
                raise RuntimeError(f"Tern exited with status {self.server.returncode}")
            if time.monotonic() >= deadline:
                raise TimeoutError(f"Waiting for Eukhe: {', '.join(sorted(pending))}")
            position = self.trace.tell()
            line = self.trace.readline()
            if not line.endswith(b"\n"):
                self.trace.seek(position)
                self.ctl("wait", "80")
                continue
            frame = json.loads(line)
            event = frame.get("command", frame["type"])
            if event in pending:
                if frame.get("success") is False:
                    raise RuntimeError(f"{event}: {frame.get('error')}")
                pending.remove(event)
        self.ctl("wait", "450")

    def drop_image(self, image):
        self.ctl("drop", ".sf-editor", "file", json.dumps(str(image), ensure_ascii=False))
        self.ctl("expect-node", "[data-role='eukhe.attachment']")
        self.ctl("media", "wait")
        self.ctl("expect-node", ".sf-img-frame")

    def send(self, text=""):
        if text:
            self.ctl("type", json.dumps(text))
        self.ctl("key", "Enter")


@contextmanager
def session(args, responses, device="desktop"):
    with tempfile.TemporaryDirectory(prefix="eukhe-tern-") as temp:
        root = Path(temp).resolve()
        workspace = root / "preview"
        workspace.mkdir()
        out = getattr(args, "out", root).resolve()
        out.mkdir(parents=True, exist_ok=True)
        env = {
            "HOME": str(root), "TMPDIR": str(root), "XDG_RUNTIME_DIR": str(root),
            "PATH": os.environ["PATH"], "SHELL": "/bin/sh",
        }
        host = {"cwd": root, "env": env}
        serve = [args.tern, "serve", "--control", "tern.sock", "--out", out]
        with (root / "rpc.jsonl").open("w+b") as trace, subprocess.Popen(
            serve, **host, stdout=subprocess.DEVNULL,
        ) as server:
            pane = Pane(server, trace, SIZES[device], host)
            try:
                deadline = time.monotonic() + 15
                while not (root / "tern.sock").is_socket():
                    if server.poll() is not None or time.monotonic() >= deadline:
                        raise RuntimeError("tern serve did not open its control socket")
                    time.sleep(0.05)
                pane.ctl("size", *map(str, pane.size))
                if device == "phone":
                    pane.ctl("phone", "on")
                pane.ctl("ready")
                launch = shlex.join([
                    "env", "EUKHE_OFFLINE=1", f"EUKHE_BIN={args.backend}", f"EUKHE_TERN_TRACE={trace.name}",
                    "EUKHE_FAUX_SCRIPT=" + json.dumps({"responses": responses}),
                    args.frontend, "--cwd", str(workspace), "--no-session",
                ])
                pane.ctl("run", json.dumps(launch, ensure_ascii=False))
                pane.wait_rpc("get_messages", "get_state")
                yield pane, workspace
            finally:
                try:
                    if server.poll() is None and (root / "tern.sock").is_socket():
                        pane.ctl("quit")
                        server.wait(timeout=5)
                finally:
                    if server.poll() is None:
                        server.kill()


def capture(args, device, appearances):
    responses = [
        tool("I'll check the preview sizes before comparing the layouts.", "cat viewports.json"),
        reply("Start with **390 × 844** for the phone and **1280 × 860** for desktop. "
              "Send me a capture so I can check the space around the composer."),
        reply("The composer has room to breathe. I'd also try a draft that wraps onto "
              "three lines to see how much of the conversation stays visible."),
    ]
    with session(args, responses, device) as (pane, workspace):
        def shot(name):
            for appearance in appearances:
                pane.ctl("appearance", appearance)
                pane.ctl("wait", "450")
                path = pane.ctl("shot", f"{device}-{appearance}-{name}")["png"]
                print(path, flush=True)
            return path

        (workspace / "viewports.json").write_text(json.dumps(SIZES) + "\n")
        image = shutil.copyfile(shot("welcome"), workspace / "preview.png")
        if device == "phone":
            pane.ctl("click", ".sf-caption")
            pane.ctl("expect-node", ".ph-typing")
        pane.send("Which viewport sizes should I use to review the chat layout?")
        pane.wait_rpc("prompt", "tool_execution_end", "agent_end")
        pane.ctl("expect-node", ".sf-work-line")
        pane.ctl("click", ".sf-work-line")
        pane.ctl("expect-node", ".sf-ansi")
        shot("conversation")
        pane.drop_image(image)
        shot("attachment")
        pane.ctl("click", "[data-role='omp.composer.send']")
        pane.wait_rpc("prompt", "agent_end")
        shot("image-only")
        pane.ctl("click", "[data-role='omp.composer.model']")
        pane.wait_rpc("get_available_models")
        shot("models")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("out", type=Path)
    args = arguments(parser)
    appearance = os.getenv("EUKHE_SHOTS_APPEARANCE")
    if appearance and appearance not in ("light", "dark"):
        parser.error("EUKHE_SHOTS_APPEARANCE must be light or dark")
    for device in SIZES:
        capture(args, device, [appearance] if appearance else ["light", "dark"])
