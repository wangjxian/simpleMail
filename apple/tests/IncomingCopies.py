"""Barrier tests against the built Swift consumer and a disposable, paused mailbox."""
from contextlib import closing
import fcntl
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
import time
import uuid

root = Path(sys.argv[2]) / "copies"
group = root / "share"
copies = root / "compose-files"
group.mkdir(parents=True)
db = root / "mail.db"
old = copies / str(uuid.uuid4()) / "old.txt"
old.parent.mkdir(parents=True)
old.write_bytes(b"old")
legacy = json.dumps([dict(path=str(old), filename=old.name, mime_type="text/plain")])
with closing(sqlite3.connect(db)) as sql:
    for name in ("schema", "schema_m23"):
        sql.executescript(Path(f"rust/crates/simplemail-core/src/{name}.sql").read_text())
    sql.executescript("""
        PRAGMA user_version=2;
        INSERT INTO accounts(id,email,provider_id,transport,keychain_ref,sync_paused,updated_at)
            VALUES ('a','a@example.test','custom','imap','unused',1,0);
    """)
    sql.execute("INSERT INTO drafts(id,account_id,subject,attachments_json,updated_at) VALUES(1,'a','old',?,0)", (legacy,))
    sql.commit()


def cmd(mode):
    return ["/usr/bin/sandbox-exec", "-p", "(version 1)(allow default)(deny network*)",
            sys.argv[1], root, mode, request]


def run(mode):
    subprocess.run(cmd(mode), check=True, timeout=15)


def wait_for(predicate):
    deadline = time.monotonic() + 10
    while not predicate():
        assert time.monotonic() < deadline, "barrier timed out"
        time.sleep(.01)


def paused(mode):
    marker = root / (mode + ".ready")
    child = subprocess.Popen(cmd(mode))
    wait_for(marker.exists)
    return child, marker


def locked():
    with packet.open("rb") as stream:
        try:
            fcntl.flock(stream, fcntl.LOCK_EX | fcntl.LOCK_NB)
            return False
        except BlockingIOError:
            return True


saved = {}


def verify():
    with closing(sqlite3.connect(db)) as sql:
        assert sql.execute("PRAGMA quick_check").fetchall() == [("ok",)]
        assert not sql.execute("PRAGMA foreign_key_check").fetchall()
        assert sql.execute("SELECT count(*) FROM outbox").fetchone() == (0,)
        assert sql.execute("SELECT subject,attachments_json FROM drafts WHERE id=1").fetchone() == ("old", legacy)
        assert old.read_bytes() == b"old"
        assert sql.execute("SELECT count(*) FROM drafts").fetchone() == (len(saved) + 1,)
        assert sql.execute("SELECT count(*) FROM share_imports").fetchone() == (len(saved),)
        for key in saved:
            row = sql.execute("""SELECT d.id, attachments_json FROM share_imports s
                               JOIN drafts d ON d.id=s.draft_id WHERE request_id=?""", (key.lower(),)).fetchone()
            assert row and saved[key] in (None, row)
            saved[key] = row
            paths = [Path(a["path"]) for a in json.loads(row[1])]
            assert len(set(paths)) == 2 and all(p.name == "same.txt" and copies in p.parents for p in paths)
            assert [p.read_bytes() for p in paths] == [b"one", b"two"]
        assert len(list(copies.rglob("same.txt"))) == 2 * len(saved)


for scenario in ("import-first", "prune-first", "interrupted", "retry-before-prune"):
    request = str(uuid.uuid4()).upper()
    packet = group / (request + ".smshare")
    run("publish")
    packet_bytes = packet.read_bytes()
    if scenario == "prune-first":
        cleaner, go = paused("prune-first")
        run("busy")
        assert packet.read_bytes() == packet_bytes
        go.unlink()
        assert cleaner.wait(timeout=10) == 0
        verify()
        run("import")
    else:
        cleaner, clean_go = paused("prune-wait")
        writer, write_go = paused("import-wait")
        with closing(sqlite3.connect(db)) as sql:
            sql.execute("BEGIN IMMEDIATE")
            write_go.unlink()
            wait_for(lambda: locked() and len(list(copies.rglob("same.txt"))) == 2 * (len(saved) + 1))
            clean_go.unlink()
            assert cleaner.wait(timeout=10) == 0
            assert locked() and packet.read_bytes() == packet_bytes
            if scenario in ("interrupted", "retry-before-prune"):
                writer.kill()
                writer.wait(timeout=10)
            sql.rollback()
        if scenario in ("interrupted", "retry-before-prune"):
            if scenario == "interrupted":
                run("prune")
                verify()
            assert packet.read_bytes() == packet_bytes
            run("import")
        else:
            assert writer.wait(timeout=10) == 0
    assert not packet.exists()
    saved[request] = None
    run("prune")
    verify()
    run("publish")
    run("replay")
    assert not packet.exists()
    verify()
    print("PASS", scenario, "restart + replay, original and duplicate names verified, outbox empty")
