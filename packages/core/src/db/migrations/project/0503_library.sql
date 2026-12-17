CREATE TABLE paper_library (
  project_id TEXT NOT NULL,
  paper_id TEXT NOT NULL,
  reading_status TEXT NOT NULL DEFAULT 'unread'
    CHECK (reading_status IN ('unread','reading','read','studied')),
  tags TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(tags)),
  metadata TEXT CHECK (metadata IS NULL OR json_valid(metadata)),
  PRIMARY KEY (project_id, paper_id),
  FOREIGN KEY (project_id, paper_id) REFERENCES project_papers(project_id, paper_id)
    ON UPDATE CASCADE ON DELETE CASCADE
);

CREATE TABLE paper_versions (
  project_id TEXT NOT NULL,
  paper_id TEXT NOT NULL,
  primary_id TEXT NOT NULL CHECK (primary_id <> paper_id),
  PRIMARY KEY (project_id, paper_id),
  FOREIGN KEY (project_id, paper_id) REFERENCES project_papers(project_id, paper_id)
    ON UPDATE CASCADE ON DELETE CASCADE,
  FOREIGN KEY (project_id, primary_id) REFERENCES project_papers(project_id, paper_id)
    ON UPDATE CASCADE ON DELETE CASCADE
);
CREATE INDEX idx_paper_versions_primary ON paper_versions(primary_id);

CREATE TABLE smart_folders (
  id TEXT NOT NULL PRIMARY KEY,
  name TEXT NOT NULL,
  name_key TEXT NOT NULL UNIQUE,
  folder_id TEXT REFERENCES paper_folders(id) ON DELETE CASCADE,
  filters TEXT NOT NULL CHECK (json_valid(filters))
);
