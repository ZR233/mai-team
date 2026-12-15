"""只读预估候选数量。文件空间按会话目录直属文件已分配块统计，不含共享账本。"""
import datetime
import json
import pathlib
import sqlite3
import sys
import uuid

root = pathlib.Path(sys.argv[1]).resolve(strict=True)
db = sqlite3.connect((root / "mai-team.sqlite3").as_uri() + "?mode=ro", uri=True)
db.execute("PRAGMA query_only=ON")
now = datetime.datetime.now(datetime.timezone.utc)
cutoff = (now - datetime.timedelta(days=5)).isoformat()
merged = (now - datetime.timedelta(days=3)).isoformat()
db.execute("BEGIN")
stats = {}
for table, column in [
    ("product_events", "timestamp"),
    ("agent_log_entries", "timestamp"),
    ("tool_trace_records", "started_at"),
    ("retired_agent_sessions", "retired_at"),
]:
    stats[table] = db.execute(
        f"SELECT count(*) FROM {table} WHERE {column} < ?", (cutoff,)
    ).fetchone()[0]
agents = {row[0] for row in db.execute("""
    SELECT agent_id FROM retired_agent_sessions
    WHERE agent_id NOT IN (
        SELECT reviewer_agent_id FROM project_review_runs
        WHERE finished_at IS NULL AND reviewer_agent_id IS NOT NULL
    ) AND (retired_at < ? OR agent_id IN (
        SELECT r.reviewer_agent_id FROM project_review_runs r
        LEFT JOIN project_pull_request_states p ON r.project_id=p.project_id AND r.pr=p.pr
        GROUP BY r.reviewer_agent_id
        HAVING COUNT(*) = COUNT(*) FILTER (WHERE p.state='merged' AND p.state_changed_at <= ?)
    ))
""", (cutoff, merged))}
waiting = {row[0] for row in db.execute("SELECT agent_id FROM retired_agent_sessions")} - agents
rows = db.execute("""
    SELECT j.id,r.reviewer_agent_id FROM project_review_jobs j
    LEFT JOIN project_review_runs r ON j.id=r.job_id
    LEFT JOIN project_pull_request_states s
        ON j.project_id=s.project_id AND j.pr=s.pr AND s.state='merged'
    WHERE j.status IN ('succeeded','failed','cancelled','superseded','skipped')
    AND j.finished_at IS NOT NULL AND (j.finished_at<? OR s.state_changed_at<=?)
    AND (j.lease_owner IS NULL OR j.lease_expires_at<=?) AND j.active_run_id IS NULL
    AND NOT EXISTS (SELECT 1 FROM project_review_cleanup_tasks c
                    WHERE c.job_id=j.id AND c.status!='succeeded')
""", (cutoff, merged, now.isoformat())).fetchall()
db.rollback()
db.close()
jobs = {job for job, _ in rows} - {job for job, agent in rows if agent in waiting}
size = 0
for agent in agents:
    path = root / "sessions/any-agent-v1/agents" / str(uuid.UUID(agent))
    if not path.is_symlink() and path.is_dir():
        size += sum(p.lstat().st_blocks * 512 for p in path.iterdir() if not p.is_symlink())
print(json.dumps(dict(at=now.isoformat(), counts=stats, jobs=len(jobs),
                      sessions=len(agents), allocated_bytes=size), indent=2))
