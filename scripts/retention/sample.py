"""从只读源复制三个指定归档到临时沙箱，验证 SQLite 完整性及终态索引，退出时清除副本。"""
import json
import pathlib
import sqlite3
import sys
import tempfile
import uuid

source = pathlib.Path(sys.argv[1]).resolve(strict=True) / 'sessions/any-agent-v1/agents'
with tempfile.TemporaryDirectory(prefix='mai-review-sample-') as tmp:
    for raw, phase in zip(sys.argv[2:], ['awaitingStorage', 'stopping', None], strict=True):
        agent = str(uuid.UUID(raw))
        path = source / agent
        current = (path / 'current-v4.json').read_bytes()
        state = json.loads(current)
        assert state['threadId'] == agent
        assert (state['state']['execution'] or {}).get('phase') == phase
        with tempfile.TemporaryDirectory(dir=tmp) as sample:
            target = pathlib.Path(sample)
            (target / 'current-v4.json').write_bytes(current)
            db = sqlite3.connect((path / 'archive-v2.sqlite3').as_uri() + '?mode=ro', uri=True)
            dest = sqlite3.connect(target / 'archive-v2.sqlite3')
            db.backup(dest, pages=128)
            db.close()
            assert dest.execute('pragma quick_check').fetchall() == [('ok',)]
            terminal = dest.execute('select count(*) from terminal_turns').fetchone()[0]
            assert (terminal > 0) == (phase is None)
            seq, encoded = dest.execute('select sequence,effect from events order by cursor desc limit 1').fetchone()
            effect = json.loads(encoded)
            assert (seq, agent) == (effect['sequence'], effect['threadId'])
            print(agent, phase, 'sequence', seq, 'terminal', terminal)
            dest.close()
