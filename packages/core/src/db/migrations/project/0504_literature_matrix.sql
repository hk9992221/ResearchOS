CREATE TABLE literature_matrix_columns (
  id TEXT NOT NULL PRIMARY KEY,
  name TEXT NOT NULL,
  instruction TEXT NOT NULL,
  position INTEGER NOT NULL
);

CREATE TABLE literature_matrix_cells (
  project_id TEXT NOT NULL,
  paper_id TEXT NOT NULL,
  column_id TEXT NOT NULL REFERENCES literature_matrix_columns(id) ON DELETE CASCADE,
  content TEXT NOT NULL CHECK (json_valid(content)),
  PRIMARY KEY (project_id, paper_id, column_id),
  FOREIGN KEY (project_id, paper_id) REFERENCES project_papers(project_id, paper_id)
    ON UPDATE CASCADE ON DELETE CASCADE
);
CREATE INDEX idx_matrix_column ON literature_matrix_cells(column_id);
