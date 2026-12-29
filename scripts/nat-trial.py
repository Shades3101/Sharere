"""Pairs and sends inside the homes made by nat-trial.sh; prints the routes."""
import os, pty, re, select, subprocess, sys, tempfile, time

cli, label = sys.argv[1], sys.argv[2]
root = tempfile.mkdtemp()
ANSI = re.compile(r"\x1b\[[0-9;]*m")


class Run:
    def __init__(self, ns, who, *args):
        env = dict(os.environ, RUST_LOG="warn,sharere_core=info", HOME=f"{root}/{who}-home")
        os.makedirs(env["HOME"], exist_ok=True)
        m, s = pty.openpty()
        self.who, self.out, self.fd = who, "", m
        self.p = subprocess.Popen(["ip", "netns", "exec", ns, cli, "--data-dir", f"{root}/{who}", "--name", who,
                                   "--internet", "on", *args], stdin=s, stdout=s, stderr=s, env=env)
        os.close(s)

    def wait(self, pattern, secs):
        end = time.time() + secs
        while True:
            m = re.search(pattern, ANSI.sub("", self.out))
            if m:
                return m
            if time.time() > end:
                sys.exit(f"{label}: TIMEOUT {self.who} {pattern!r}\n{self.out[-3000:]}")
            if select.select([self.fd], [], [], 0.3)[0]:
                try:
                    self.out += os.read(self.fd, 65536).decode(errors="replace")
                except OSError:
                    if not re.search(pattern, ANSI.sub("", self.out)):
                        sys.exit(f"{label}: {self.who} ended\n{self.out[-3000:]}")

    def say(self, text):
        time.sleep(0.3)
        os.write(self.fd, (text + "\n").encode())


ann = Run("ha", "Ann", "invite")
code = ann.wait(r"sharere-invite-[a-z2-7]+", 40).group(0)
bob = Run("hb", "Bob", "join", code)
bob.wait(r"Same code\?", 60)
ann.wait(r"show the code \d{6}", 20)
ann.say("y"), bob.say("y")
bob.wait(r"Is Ann your own device", 60), bob.say("y")
ann.wait(r"own device\?", 30), ann.say("y")
bob.p.wait(20)
for size in (3_600_000, 20_000_000):
    with open(f"{root}/f{size}.bin", "wb") as f:
        f.write(os.urandom(size))
    t = time.time()
    s = Run("hb", "Bob", "send", "Ann", f"{root}/f{size}.bin")
    s.wait(r'(sent id=|not sent)', 170)
    text = ANSI.sub("", s.out)
    routes = re.findall(r'route="([^"]+)', text)
    notes = re.findall(r"direct path found.*|no direct path.*", text)
    print(f"RESULT {label} {size / 1e6:.1f} MB: {time.time() - t:.0f} s, routes {routes} {notes}", flush=True)
    s.p.wait(20)
ann.p.terminate()
