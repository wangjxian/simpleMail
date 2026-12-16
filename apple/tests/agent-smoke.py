"""Run after a Debug Xcode build and cargo build -p simplemail-cli. Pass the Debug products directory."""
import atexit
import json
import os
from pathlib import Path
import plistlib
import shutil
import subprocess
import sys
import tempfile
import time
import uuid

root = Path(__file__).resolve().parents[2]
sources = root / 'apple/SimpleMail'
products = Path(sys.argv[1]).resolve()
cli = root / 'rust/target/debug/simplemail'
bundle_id = 'dev.wangjx.SimpleMail.m25.' + uuid.uuid4().hex[:10]
container = Path.home() / 'Library/Containers' / bundle_id
for artifact in (container, Path.home() / 'Library/Application Scripts' / bundle_id,
                 Path(subprocess.check_output(['getconf', 'DARWIN_USER_CACHE_DIR'], text=True).strip()) / bundle_id):
    if os.path.lexists(artifact):
        raise RuntimeError(artifact)
    atexit.register(lambda path=artifact: shutil.rmtree(path) if path.exists() else None)


def exercise(home):
    def call(*args, account='fixture', denied=False):
        flags = ['--account', account] if account else []
        p = subprocess.run([cli, *args, *flags], env={**os.environ, 'HOME': str(home)},
                           capture_output=True, text=True, timeout=15)
        assert (p.returncode != 0) == denied, (args, p.stdout, p.stderr)
        if denied:
            assert 'error' in json.loads(p.stderr)
        else:
            return json.loads(p.stdout)

    assert [a['id'] for a in call('accounts', account=None)['items']] == ['fixture']
    call('list', account='private', denied=True)
    page = call('list', '--limit', '1')
    assert page['items'][0]['id'] == 60
    assert call('list', '--cursor', page['cursor'])['items'][0]['id'] == 59
    assert call('search', 'Fixture')['items']
    assert 'benchmark' in call('read', '60')['body']
    assert call('thread', '60')['items'][0]['id'] == 60
    output = home / 'test.txt'
    call('attachment', '59', '--attachment', '1', '--output', output, denied=True)
    call('attachment', '60', '--attachment', '1', '--output', output)
    assert output.read_bytes() == b'abc'
    call('trash', '60', denied=True)
    call('move', '60', '--folder', '2', denied=True)
    call('read', '61', denied=True)
    call('mark-unread', '60')
    assert call('read', '60')['unread']
    assert call('list', '--unread')['items'][0]['id'] == 60
    call('star', '60')
    assert call('read', '60')['starred']
    draft = call('draft', 'create', '--to', 'test@example.test', '--subject', '草稿', '--body', '<a>\n你好')
    key = str(draft['id'])
    assert '&lt;a&gt;<br>你好' in call('draft', 'get', key)['bodyHtml']
    assert call('reply', '60', '--body', '收到')['to'] == ['sender@example.test']
    assert len(call('draft', 'list')['items']) == 2
    assert call('draft', 'send', key)['state'] == 'awaiting_user'
    assert not call('outbox')['items']
    print('Agent smoke passed')


with tempfile.TemporaryDirectory(dir='/tmp') as tmp:
    home = Path(tmp)
    bundle = home / 'SimpleMail.app'
    shutil.copytree(products / bundle.name, bundle, symlinks=True)
    info = bundle / 'Contents/Info.plist'
    metadata = plistlib.loads(info.read_bytes())
    metadata['CFBundleIdentifier'] = bundle_id
    info.write_bytes(plistlib.dumps(metadata))
    for schema in ['schema.sql', 'schema_m23.sql']:
        shutil.copy(root / 'rust/crates/simplemail-core/src' / schema, bundle / 'Contents/Resources')
    main = sources / 'App/SimpleMailApp.swift'
    probe = home / main.name
    probe.write_text(main.read_text().replace('struct SimpleMailApp: App {', '''struct SimpleMailApp: App {
    init() { M25Probe.seed() }
''').replace('.background(WindowActions(store: store))', '''.background(WindowActions(store: store))
                .task {
                    await store.start()
                    while store.engine == nil { try? await Task.sleep(for: .milliseconds(50)) }
                    let access = store.agentAccess
                    precondition(!access.enabled)
                    access.start(store)
                    precondition(access.enabled, access.error ?? "socket")
                    access.accounts = ["fixture"]
                    access.attachments = true
                    access.drafts = true
                    access.organize = true
                }'''))
    fixture = home / 'M25Probe.swift'
    fixture.write_text((root / 'apple/tests/M25Probe.swift').read_text().replace('sql("COMMIT")', '''let attachment = support.appendingPathComponent("cache/attachments/\\(digest)/1/test.txt").resolvingSymlinksInPath()
        try files.createDirectory(at: attachment.deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data("abc".utf8).write(to: attachment)
        sql("""
        INSERT INTO attachments(id,message_id,part_id,filename,mime_type,size,local_path)
        VALUES (1,60,'1','test.txt','text/plain',3,'\\(attachment.path.replacingOccurrences(of: "'", with: "''"))');
        INSERT INTO accounts(id,email,provider_id,transport,keychain_ref,sync_paused,updated_at)
        VALUES ('private','hidden@example.test','custom','imap','unused-hidden',1,0);
        INSERT INTO folders(id,account_id,remote_name,display_name,role) VALUES (2,'fixture','Trash','Trash','trash');
        INSERT INTO messages(id,account_id,thread_key,subject,from_addr,received_at,is_read)
        VALUES (61,'private','hidden','Hidden','hidden@example.test',0,0);
        COMMIT;
        """)'''))
    assert 'M25Probe.seed()' in probe.read_text() and 'unused-hidden' in fixture.read_text()
    executable = bundle / 'Contents/MacOS/SimpleMail'
    subprocess.run(['xcrun', 'swiftc', '-swift-version', '6', '-target', os.uname().machine + '-apple-macosx26.0',
                    '-module-name', 'SimpleMail', '-I', products, '-I', products / 'include',
                    *[p for p in sources.rglob('*.swift') if p != main and p.name != 'SimpleMailiOSApp.swift'
                      and not {'iOS', 'Extensions'}.intersection(p.relative_to(sources).parts)], probe, fixture,
                    products / 'SimpleMailCore.o', products / 'libSimpleMailCoreFFI.a', '-o', executable], check=True)
    subprocess.run(['codesign', '-f', '-s', '-', '--entitlements', sources / 'App/SimpleMail.entitlements', bundle], check=True)
    link = home / 'Library/Containers/dev.wangjx.SimpleMail'
    link.parent.mkdir(parents=True)
    link.symlink_to(container)
    with subprocess.Popen([executable]) as app:
        try:
            for _ in range(200):
                assert app.poll() is None
                if (container / 'Data/agent.sock').is_socket():
                    break
                time.sleep(.1)
            exercise(home)
        finally:
            app.terminate()
            app.wait(timeout=8)
