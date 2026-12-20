CREATE TABLE paper_sources (
  paper_id TEXT PRIMARY KEY NOT NULL,
  primary_id TEXT,
  original_revision TEXT,
  synced_at TEXT
);

CREATE TABLE paper_attachments (
  id TEXT PRIMARY KEY NOT NULL,
  paper_id TEXT NOT NULL,
  name TEXT NOT NULL,
  kind TEXT NOT NULL CHECK (kind IN ('pdf','file','document','translation')),
  current_revision TEXT NOT NULL,
  created_at TEXT NOT NULL,
  removed_at TEXT
);
CREATE INDEX idx_paper_attachments_paper ON paper_attachments(paper_id,removed_at);

CREATE TABLE paper_attachment_revisions (
  id TEXT PRIMARY KEY NOT NULL,
  attachment_id TEXT NOT NULL REFERENCES paper_attachments(id),
  file_hash TEXT NOT NULL CHECK(length(file_hash)=64),
  file_size INTEGER NOT NULL CHECK(file_size>=0),
  parent_revision TEXT REFERENCES paper_attachment_revisions(id),
  created_at TEXT NOT NULL
);
CREATE INDEX idx_paper_revisions_attachment ON paper_attachment_revisions(attachment_id);

CREATE TABLE paper_anchors (
  id TEXT PRIMARY KEY NOT NULL,
  paper_id TEXT NOT NULL,
  revision_id TEXT NOT NULL REFERENCES paper_attachment_revisions(id),
  locator TEXT NOT NULL CHECK(json_valid(locator)),
  quote TEXT NOT NULL,
  created_at TEXT NOT NULL
);
CREATE INDEX idx_paper_anchors_paper ON paper_anchors(paper_id);

CREATE TABLE paper_reading_jobs (
  id TEXT PRIMARY KEY NOT NULL,
  paper_id TEXT NOT NULL,
  revision_id TEXT NOT NULL REFERENCES paper_attachment_revisions(id),
  state TEXT NOT NULL,
  params TEXT NOT NULL CHECK(json_valid(params)),
  progress TEXT NOT NULL CHECK(json_valid(progress)),
  updated_at TEXT NOT NULL
);
INSERT INTO index_sources(source,updated_at) VALUES ('paper_fulltext','1970-01-01T00:00:00.000Z');
INSERT OR IGNORE INTO search_pending SELECT 'paper',paper_id FROM project_papers;
CREATE TRIGGER search_paper_attachments_insert AFTER INSERT ON paper_attachments BEGIN
  INSERT INTO search_pending VALUES('paper',NEW.paper_id) ON CONFLICT DO NOTHING;
END;
CREATE TRIGGER search_paper_attachments_update AFTER UPDATE ON paper_attachments BEGIN
  INSERT INTO search_pending VALUES('paper',NEW.paper_id) ON CONFLICT DO NOTHING;
END;
CREATE TRIGGER search_paper_attachments_delete AFTER DELETE ON paper_attachments BEGIN
  INSERT INTO search_pending VALUES('paper',OLD.paper_id) ON CONFLICT DO NOTHING;
END;
CREATE TRIGGER search_project_papers_insert AFTER INSERT ON project_papers BEGIN
  INSERT INTO search_pending VALUES('paper',NEW.paper_id) ON CONFLICT DO NOTHING;
END;
CREATE TRIGGER search_project_papers_delete AFTER DELETE ON project_papers BEGIN
  INSERT INTO search_pending VALUES('paper',OLD.paper_id) ON CONFLICT DO NOTHING;
END;
CREATE TRIGGER search_project_papers_update AFTER UPDATE ON project_papers BEGIN
  INSERT INTO search_pending VALUES('paper',NEW.paper_id) ON CONFLICT DO NOTHING;
END;
CREATE TRIGGER search_paper_sources_update AFTER UPDATE ON paper_sources BEGIN
  INSERT INTO search_pending VALUES('paper',NEW.paper_id) ON CONFLICT DO NOTHING;
END;
