CREATE TABLE note_versions (
  id INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
  note_id TEXT NOT NULL REFERENCES notes(id) ON DELETE CASCADE,
  markdown TEXT NOT NULL,
  saved_at TEXT NOT NULL
);
CREATE INDEX idx_note_versions_note ON note_versions(note_id, id);
