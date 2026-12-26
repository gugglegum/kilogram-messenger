"""Exercise two real owners on loopback with a trusted local pipe controller.

The controller supplies keys for disposable profiles, pins both fresh offers
and observes the exchange. Only the Rust clients send and accept network
frames. No external address, discovery service or real account.
"""
import argparse
from contextlib import contextmanager
from hashlib import sha256
import json
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import threading

from contract_cases import CASES


def digest(value):
    return sha256(json.dumps(value, separators=(",", ":"), sort_keys=True).encode()).hexdigest()


def write(path, value):
    with path.open("x", encoding="utf-8") as out:
        json.dump(value, out, indent=2)


class Peer:
    def __init__(self, exe, path, engine, *, lifetime=120):
        self.exe = exe
        self.lifetime = lifetime
        self.path = path
        self.init = dict(path=str(path), engine=engine, device=list(os.urandom(32)),
                         storage=list(os.urandom(32)))
        self.proc = None
        self.sessions = []

    def start(self):
        assert self.proc is None
        self.proc = subprocess.Popen([self.exe], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        # One external safety deadline per process, no polling of the owner.
        self.guard = threading.Timer(self.lifetime, self.proc.kill)
        self.guard.start()
        self.send(self.init)

    def send(self, value):
        self.proc.stdin.write(json.dumps(value).encode() + b"\n")
        self.proc.stdin.flush()

    def read(self):
        line = self.proc.stdout.readline(2**20)
        if not line.endswith(b"\n"):
            raise RuntimeError(f"probe {self.proc.pid} closed unexpectedly")
        return json.loads(line)

    def call(self, cmd, arg=None):
        self.send(cmd if arg is None else {cmd: arg})
        return self.read()

    def ready(self):
        reply = self.read()
        assert reply["pid"] == self.proc.pid
        self.certificate = reply["certificate"]
        self.connected = None
        self.sessions.append(dict(pid=reply["pid"], outgoing=[], incoming=[]))
        if self.init["engine"] == "Segmented":
            storage = self.call("storage")
            assert storage["archive"]["bytes"] == storage["opening"]["archive_read_bytes"] == 0
            assert storage["opening"]["replay"]["commits"] <= 258
            self.sessions[-1]["storage"] = storage
            prior, current = reply["prior_card"], reply["card"]
            status = self.call("status")
            assert current["scope"] == reply["scope"] and not current["needs_refresh"]
            assert current["incoming"] == status["frontier"] and current["outstanding"] == status["debt"]
            if "reopen" in self.init:
                assert prior["scope"] == current["scope"] and prior["peer"] == current["peer"]
                assert prior["needs_refresh"] or prior == current
            else:
                assert prior is None
            self.native = reply.get("native", False)
            expected_repair = not self.native and len(self.sessions) > 1 and self.sessions[-2]["exit"] == 73
            assert reply["catalog_repair"] == expected_repair
            self.sessions[-1].update(prior_card=prior, card=current, repaired=expected_repair)
        return reply["scope"]

    def stop(self, crash=False):
        state = self.call("status")
        if crash:
            self.send("crash")
        else:
            end = self.call("close")
            assert end["number"] == state["frontier"]["number"] + state["pending"]
            if self.init["engine"] == "Segmented":
                self.sessions[-1]["close_writes"] = end["writes"]
        code = self.proc.wait(timeout=10)
        assert code == (73 if crash else 0)
        self.guard.cancel()
        self.guard.join()
        assert self.proc.stdout.read() == b""
        self.proc.stdout.close()
        self.proc.stdin.close()
        self.proc = None
        self.sessions[-1].update(exit=code, before_stop=state, length=self.path.stat().st_size,
                                 file_sha256=sha256(self.path.read_bytes()).hexdigest())
        if self.init["engine"] == "Segmented":
            directory = Path(str(self.path) + ".chats")
            archive, = directory.glob("*.kga")
            blocks = sorted(archive.glob("*.block"))
            queues = sorted(archive.glob("*.kgw"))
            linked = sorted(archive.glob("*.pending"))
            assert all(len(p.stem) == 16 and int(p.stem, 16) >= 0 for p in linked)
            assert set(blocks + queues + linked) == set(archive.iterdir())
            journals = sorted(directory.glob("*.kgj[01]"))
            assert len(journals) == 2 and not self.path.with_suffix(".catalog").exists()
            assert all(f.stem == archive.stem for f in journals)
            logs = sorted(directory.glob("active.kgp[01]"))
            files = [self.path, *journals, *blocks, *queues, *linked]
            if self.native:
                assert not logs
                files.append(Path(str(self.path) + ".lock"))
                base = directory / archive.stem
                logs = [base, base.with_suffix(".kgi0"), base.with_suffix(".kgi1")]
                self.sessions[-1]["native"] = True
            else:
                assert len(logs) == 2
            files.extend(logs)
            assert set(directory.iterdir()) == set([archive, *journals, *logs])
            self.sessions[-1].update(
                queue_length=sum(f.stat().st_size for f in queues),
                archive_length=sum(f.stat().st_size for f in blocks),
                archive_sha256=sha256(b"".join(f.read_bytes() for f in blocks)).hexdigest(),
                profile_files={str(f.relative_to(self.path.parent)): [f.stat().st_size, sha256(f.read_bytes()).hexdigest()] for f in files},
            )

    def restart(self, crash=False):
        self.stop(crash)
        self.start()
        assert self.ready() == self.init["reopen"][1]

    def cleanup(self):
        if self.proc is not None:
            self.guard.cancel()
            self.guard.join()
            if self.proc.poll() is None:
                self.proc.kill()
            self.proc.communicate(timeout=10)


@contextmanager
def pair(exe, engine, *, root=None, lifetime=120):
    with TemporaryDirectory(prefix="kilogram-direct-v2-", dir=root) as directory:
        a, b = [Peer(exe, Path(directory) / str(i), engine, lifetime=lifetime) for i in range(2)]
        try:
            a.start()
            b.start()
            x, y = a.read()["offer"], b.read()["offer"]
            assert x["device"] != y["device"] and a.proc.pid != b.proc.pid
            a.send(dict(expected=y["device"], peer=y))
            b.send(dict(expected=x["device"], peer=x, hello=a.read()["hello"]))
            scope = a.ready()
            assert b.ready() == scope
            a.init["reopen"] = [y["device"], scope]
            b.init["reopen"] = [x["device"], scope]
            yield a, b
            a.stop()
            b.stop()
        finally:
            a.cleanup()
            b.cleanup()


def inspect(peer, number, outgoing):
    return peer.call("row", dict(number=number, outgoing=outgoing))


def transport(source, target, kind, number=None):
    if source.connected != target.certificate or target.connected != source.certificate:
        port = target.call("listen")
        source.send(dict(dial=dict(port=port, certificate=target.certificate)))
        assert target.call("accept", source.certificate) is True
        assert source.read() is True
        source.connected, target.connected = target.certificate, source.certificate
    outgoing = source.call("send_" + kind, number)
    incoming, answer = target.call("take")
    assert outgoing == incoming
    source.sessions[-1]["outgoing"].append([kind, number, bytes(outgoing).hex()])
    target.sessions[-1]["incoming"].append([kind, number, bytes(incoming).hex()])
    return answer


def exact(exe, engine, case):
    rows, trace = [], []
    checkpoints = []

    def sample(stage):
        if engine == "Segmented" and case == "one_way":
            checkpoints.append([stage, *[p.call("writes") for p in peers]])

    with pair(exe, engine) as peers:
        sample("setup")
        for command in CASES[case]:
            a, b = peers[command.role], peers[1-command.role]
            req = list(bytes.fromhex(command.request))
            event = a.call("send", dict(request=req, text=command.body))
            n, sent = a.call("lookup", req)
            assert event == sent and a.call("status")["debt"] == 1
            sample("send")
            wire = a.call("envelope", n)
            assert transport(a, b, "original", n) == sent
            assert b.call("proof", n) is None
            assert b.call("buffered", n)["text"] == command.body
            assert b.call("flush") == dict(number=n, event=sent)
            orig, outgoing = inspect(a, n, True)
            copy, readable = inspect(b, n, False)
            assert outgoing == sent and orig["number"] == n
            proof = b.call("proof", n)
            assert proof["number"] == n
            sample("receive")
            assert transport(b, a, "receipt", n) == 0
            committed = a.call("committed", n)
            assert proof == committed and a.call("envelope", n) is None
            sample("ack")
            debt = a.call("status")["debt"]
            rows.append(dict(role=command.role, ordinal=copy["number"],
                             request=bytes(orig["request"]).hex(), sent=bytes(sent).hex(),
                             readable=bytes(readable).hex(), receipt_for=bytes(proof["event"]).hex(),
                             received_receipt=digest(proof), committed_receipt=digest(committed),
                             both_bodies_match=(copy == orig and copy["text"] == command.body), debt=debt))
            trace.append(dict(sender=a.proc.pid, receiver=b.proc.pid, request=orig["request"],
                              send_id=sent, receiver_id=readable, wire_hash=digest(wire),
                              proof=proof, committed=committed, debt=debt))
        for peer in peers:
            if engine == "Segmented":
                assert peer.call("checkpoint") == 1
                peer.sessions[-1]["cut_writes"] = peer.call("writes")
            peer.restart()
            assert peer.call("status")["debt"] == 0
            if engine == "Segmented":
                opened = peer.sessions[-1]["storage"]
                assert opened["generation"] == 1 and opened["opening"]["replay"]["commits"] == 0
        for cmd, record in zip(CASES[case], trace, strict=True):
            n = record["proof"]["number"]
            a, b = peers[cmd.role], peers[1-cmd.role]
            assert a.call("lookup", record["request"]) == [n, record["send_id"]]
            assert a.call("committed", n) == record["committed"] == b.call("proof", n)
            orig, event = inspect(a, n, True)
            assert event == record["send_id"] and orig["text"] == cmd.body
            assert inspect(b, n, False) == [orig, event]
        cursor = [p.call("status")["frontier"]["number"] + 1 for p in reversed(peers)]
        for role, sender in enumerate(peers):
            sent = sender.call("page", dict(outgoing=True, limit=50))
            received = peers[1-role].call("page", dict(outgoing=False, limit=50))
            assert sent == received and len(sent) == cursor[role] - 1
            assert [event for _, event in sent] == [
                item["send_id"] for cmd, item in zip(CASES[case], trace, strict=True)
                if cmd.role == role
            ]
            sender.sessions[-1]["page_events"] = [ev for _, ev in sent]
    return dict(rows=rows, cursor=cursor), dict(trace=trace, writes=checkpoints, sessions=[p.sessions for p in peers])


def recovery(exe, engine):
    with pair(exe, engine) as (a, b):
        b.stop()
        events, envelopes, proofs = [], [], []
        for i in range(1, 11):
            events.append(a.call("send", dict(request=[i]*16, text=f"offline-{i}")))
            envelopes.append(a.call("envelope", i))
        if engine == "Segmented":
            assert a.call("prepare") and a.call("finish")
            assert a.call("storage")["generation"] == 1
        a.restart(crash=True)
        if engine == "Segmented":
            assert a.sessions[-1]["prior_card"]["needs_refresh"]
            assert a.sessions[-1]["card"]["outgoing"]["number"] == 10
        assert a.call("status")["debt"] == 10
        b.start()
        assert b.ready() == b.init["reopen"][1]
        assert a.call("send", dict(request=[1]*16, text="offline-1")) == events[0]
        before = b.call("status")
        for i, original in enumerate(envelopes, 1):
            replay = a.call("envelope", i)
            assert replay == original and transport(a, b, "original", i) == events[i-1]
        volatile = b.call("status")
        assert volatile["pending"] == 10 and volatile["stats"] == before["stats"]
        assert b.call("proof", 10) is None
        b.restart(crash=True)
        after = b.call("status")
        assert after["frontier"] == before["frontier"] and after["pending"] == 0
        plan = transport(b, a, "frontier")
        assert plan == [[i, False] for i in range(1, 11)]
        for n, _ in plan:
            assert a.call("envelope", n) == envelopes[n-1]
            assert transport(a, b, "original", n) == events[n-1]
        prefix = b.call("flush")
        assert prefix == dict(number=10, event=events[-1])
        batch = b.call("status")
        assert batch["stats"]["commits"] == before["stats"]["commits"] + 1
        lost = b.call("proof", 10)
        if engine == "Segmented":
            assert b.call("checkpoint") == 1
        b.restart(crash=True)
        proof_plan = transport(b, a, "frontier")
        assert proof_plan == [[i, True] for i in range(1, 11)]
        assert lost == b.call("proof", 10) and a.call("status")["debt"] == 10
        for n, _ in proof_plan:
            proofs.append(b.call("proof", n))
            assert transport(b, a, "receipt", n) == 10-n
            assert inspect(a, n, True) == inspect(b, n, False)
        assert transport(b, a, "receipt", 10) == 0
        if engine == "Segmented":
            assert a.call("checkpoint") == 2
            collection = a.call("storage")["collection"]
            assert collection["history_appended"] == 0 and collection["envelopes_retired"] == 10
            assert collection["outbox_reclaimed"] == a.sessions[0]["queue_length"] > 0
            a.sessions[-1]["retired"] = collection
            a.sessions[-1]["compact_written"] = a.call("compact")
        last = a.call("send", dict(request=[11]*16, text="unknown last"))
        tail = a.call("envelope", 11)
        assert transport(a, b, "original", 11) == last
        b.restart(crash=True)
        assert transport(b, a, "frontier") == [[11, False]]
        assert a.call("envelope", 11) == tail
        assert transport(a, b, "original", 11) == last
        b.restart()
        assert b.call("status")["frontier"] == dict(number=11, event=last)
        assert transport(b, a, "receipt", 11) == 0
        back = b.call("send", dict(request=[12]*16, text="return"))
        assert transport(b, a, "original", 1) == back
        a.restart()
        assert transport(a, b, "receipt", 1) == 0
        b.restart()
        assert a.call("status")["debt"] == b.call("status")["debt"] == 0
        assert inspect(b, 1, True) == inspect(a, 1, False)
        assert inspect(a, 11, True) == inspect(b, 11, False)
    return dict(events=events, envelopes=list(map(digest, envelopes)), proofs=proofs,
                lost=lost, before=before, volatile=volatile, after=after, batch=batch,
                plan=plan, proof_plan=proof_plan, tail=last, reverse=back,
                sessions=[a.sessions,b.sessions])


def main():
    if not __debug__:
        raise RuntimeError("Run without -O")
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("exe", type=Path)
    cli.add_argument("output", type=Path)
    cli.add_argument("--writes-only", action="store_true")
    cli.add_argument("--redb-control", action="store_true")
    args = cli.parse_args()
    args.output.mkdir(exist_ok=False)
    exe = args.exe.resolve(strict=True)
    checksum = sha256(exe.read_bytes()).hexdigest()
    if args.writes_only:
        observations, raw = exact(exe, "Segmented", "one_way")
        write(args.output / "Segmented-one_way.json", raw)
        write(args.output / "Segmented.json", {"one_way": observations})
        assert sha256(exe.read_bytes()).hexdigest() == checksum
        write(args.output / "image.json", dict(sha256=checksum))
        print("Segmented 40 durable deliveries and reopen passed")
        return
    for engine in (("Journal", "Redb", "Segmented") if args.redb_control else ("Journal", "Segmented")):
        receipts = {}
        for case in CASES:
            receipts[case], raw = exact(exe, engine, case)
            write(args.output / f"{engine}-{case}.json", raw)
            print(engine, case, len(raw["trace"]), "pairs checked after reopen", flush=True)
        write(args.output / f"{engine}.json", receipts)
        result = recovery(exe, engine)
        write(args.output / f"{engine}-recovery.json", result)
        print(engine, "offline, volatile loss, lost receipt, last message, return passed", flush=True)
    assert sha256(exe.read_bytes()).hexdigest() == checksum
    write(args.output / "image.json", dict(sha256=checksum))


if __name__ == "__main__":
    main()
