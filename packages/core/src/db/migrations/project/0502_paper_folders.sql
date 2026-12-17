CREATE TABLE paper_folders (
  id TEXT NOT NULL PRIMARY KEY,
  parent_id TEXT REFERENCES paper_folders(id) ON DELETE CASCADE,
  name TEXT NOT NULL,
  name_key TEXT NOT NULL
);
CREATE UNIQUE INDEX ux_paper_folders_sibling ON paper_folders(parent_id, name_key);
CREATE UNIQUE INDEX ux_paper_folders_root ON paper_folders(name_key) WHERE parent_id IS NULL;

CREATE TABLE paper_folder_items (
  folder_id TEXT NOT NULL REFERENCES paper_folders(id) ON DELETE CASCADE,
  project_id TEXT NOT NULL,
  paper_id TEXT NOT NULL,
  PRIMARY KEY (folder_id, paper_id),
  FOREIGN KEY (project_id, paper_id) REFERENCES project_papers(project_id, paper_id)
    ON UPDATE CASCADE ON DELETE CASCADE
);
CREATE INDEX idx_paper_folder_items_paper ON paper_folder_items(paper_id);
