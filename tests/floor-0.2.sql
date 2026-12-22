CREATE TABLE IF NOT EXISTS agents (
  id INTEGER PRIMARY KEY, key TEXT NOT NULL UNIQUE, project TEXT NOT NULL, area TEXT NOT NULL,
  knows TEXT NOT NULL DEFAULT '', joined_at TEXT NOT NULL DEFAULT (datetime('now')),
  seen_at TEXT NOT NULL DEFAULT (datetime('now')));
CREATE TABLE IF NOT EXISTS entries (
  id INTEGER PRIMARY KEY, agent_id INTEGER NOT NULL REFERENCES agents(id),
  project TEXT NOT NULL, area TEXT NOT NULL,
  kind TEXT NOT NULL CHECK (kind IN ('change','ask','say','reply')),
  global INTEGER NOT NULL DEFAULT 0, body TEXT NOT NULL, item TEXT, supersedes TEXT, evidence TEXT,
  topics TEXT NOT NULL DEFAULT '', reply_to INTEGER REFERENCES entries(id),
  root INTEGER REFERENCES entries(id), created_at TEXT NOT NULL DEFAULT (datetime('now')));
CREATE TABLE IF NOT EXISTS deliveries (
  entry_id INTEGER NOT NULL REFERENCES entries(id), agent_id INTEGER NOT NULL REFERENCES agents(id),
  reason TEXT NOT NULL, read_at TEXT, acked_at TEXT, note TEXT, effect INTEGER,
  PRIMARY KEY (entry_id, agent_id));
CREATE TABLE IF NOT EXISTS depends (
  agent_id INTEGER NOT NULL REFERENCES agents(id), item TEXT NOT NULL, PRIMARY KEY (agent_id, item));
CREATE TABLE IF NOT EXISTS useful (
  entry_id INTEGER NOT NULL REFERENCES entries(id), agent_id INTEGER NOT NULL REFERENCES agents(id),
  why TEXT NOT NULL, PRIMARY KEY (entry_id, agent_id));
CREATE TABLE IF NOT EXISTS sessions (claude_id TEXT PRIMARY KEY, key TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS frozen (project TEXT PRIMARY KEY);
CREATE TRIGGER IF NOT EXISTS entries_no_update BEFORE UPDATE ON entries
  BEGIN SELECT RAISE(ABORT, 'entries are append-only'); END;
CREATE TRIGGER IF NOT EXISTS entries_no_delete BEFORE DELETE ON entries
  BEGIN SELECT RAISE(ABORT, 'entries are append-only'); END;
INSERT INTO agents (id,key,project,area) VALUES (1,'name:old','p','old'),(2,'name:two','p','two');
INSERT INTO entries (id,agent_id,project,area,kind,body,topics) VALUES (1,1,'p','old','say','first','x');
INSERT INTO entries (id,agent_id,project,area,kind,body,reply_to,root) VALUES (2,2,'p','two','reply','second',1,1);
INSERT INTO entries (id,agent_id,project,area,kind,body) VALUES (3,2,'p','two','ask','third');
