"""Run independent Mac editors and startup cleanup against a paused test mailbox."""
from contextlib import closing
from pathlib import Path
import fcntl
import json
import os
import sqlite3
import subprocess
import sys
import time
import uuid


def start(mode):
    return subprocess.Popen(
        ["/usr/bin/sandbox-exec", "-p", "(version 1)(allow default)(deny network*)", sys.argv[1], root, mode],
        env=dict(os.environ, HOME=str(home), CFFIXED_USER_HOME=str(home)),
    )


def finish(child):
    assert child.wait(timeout=12) == 0


def wait_for(marker):
    deadline = time.monotonic() + 8
    while not marker.exists():
        assert time.monotonic() < deadline, "editor barrier timed out"
        time.sleep(.01)


def readback():
    with closing(sqlite3.connect(db)) as sql:
        assert sql.execute("PRAGMA quick_check").fetchone() == ("ok",)
        assert not sql.execute("PRAGMA foreign_key_check").fetchall()
        assert not sql.execute("SELECT id FROM outbox").fetchall()
        rows = sql.execute("SELECT id,subject,attachments_json FROM drafts ORDER BY id").fetchall()
        assert rows[:2] == [(1, "plain", "[]"), (2, "old", legacy)]
        assert rows[3:] in ([], [(4, "unsaved", "[]")])
        assert old.read_bytes() == b"old" and (root / "manual.txt").read_bytes() == b"manual"
        return rows[2][1], json.loads(rows[2][2])


for mode in ("busy", "active", "autosave"):
    home = Path(sys.argv[2]) / mode
    root = home / "Library/Application Support/dev.wangjx.SimpleMail"
    old = root / "compose-files" / str(uuid.uuid4()) / "keep.txt"
    old.parent.mkdir(parents=True)
    old.write_bytes(b"old")
    legacy = json.dumps([dict(path=str(old), filename=old.name, mime_type="text/plain")])
    db = root / "mail.db"
    with closing(sqlite3.connect(db)) as sql:
        for name in ("schema", "schema_m23"):
            sql.executescript(Path(f"rust/crates/simplemail-core/src/{name}.sql").read_text())
        sql.executescript("""
            PRAGMA user_version=2;
            INSERT INTO accounts(id,email,provider_id,transport,keychain_ref,sync_paused,updated_at)
                VALUES ('a','a@example.test','custom','imap','unused',1,0);
            INSERT INTO drafts(id,account_id,subject,updated_at) VALUES (1,'a','plain',0);
        """)
        sql.execute("INSERT INTO drafts(id,account_id,subject,attachments_json,updated_at) VALUES(2,'a','old',?,0)", (legacy,))
        sql.commit()
    finish(start("seed"))
    _, initial = readback()
    copy = Path(initial[0]["path"])
    assert copy.read_bytes() == b"manual"
    if mode == "autosave":
        saved = root / "aside"
        copy.rename(saved)
        finish(start("invalid"))
        copy.symlink_to(saved)
        finish(start("invalid"))
        copy.unlink()
        saved.rename(copy)
        finish(start(mode))
        assert readback() == ("retry", initial) and copy.read_bytes() == b"manual"
    else:
        if mode == "busy":
            cleaner = start("hold")
            wait_for(root / "locked")
        editor = start(mode)
        wait_for(root / "ready")
        if mode == "busy":
            (root / "locked").unlink()
            finish(cleaner)
        with (root / ".compose.lock").open("rb") as lock:
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                assert mode == "busy"
            except BlockingIOError:
                assert mode == "active"
        finish(start("remove"))
        assert readback() == ("removed", []) and copy.exists()
        finish(start("prune"))
        assert copy.exists() == (mode == "active")
        (root / "ready").unlink()
        finish(editor)
        if mode == "busy":
            assert readback() == ("removed", []) and not copy.exists()
        else:
            assert readback() == ("protected", initial) and copy.read_bytes() == b"manual"
    print("PASS manual draft", mode, "old draft, original files and empty outbox verified")
