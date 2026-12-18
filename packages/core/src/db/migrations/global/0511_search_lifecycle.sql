ALTER TABLE paper_index_dirty ADD COLUMN revision INTEGER NOT NULL DEFAULT 0;
CREATE TABLE search_pending (entity_type TEXT NOT NULL, entity_id TEXT NOT NULL, PRIMARY KEY(entity_type, entity_id));
INSERT OR IGNORE INTO search_pending SELECT 'paper', id FROM papers;
INSERT OR IGNORE INTO search_pending SELECT entity_type, entity_id FROM paper_index_docs WHERE entity_type = 'paper';
CREATE TRIGGER search_papers_insert AFTER INSERT ON papers BEGIN
  INSERT OR IGNORE INTO search_pending VALUES ('paper', NEW.id);
END;
CREATE TRIGGER search_papers_update AFTER UPDATE ON papers BEGIN
  INSERT OR IGNORE INTO search_pending VALUES ('paper', NEW.id);
END;
CREATE TRIGGER search_papers_delete AFTER DELETE ON papers BEGIN
  INSERT OR IGNORE INTO search_pending VALUES ('paper', OLD.id);
END;
