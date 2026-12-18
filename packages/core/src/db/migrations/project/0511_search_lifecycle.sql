ALTER TABLE index_dirty ADD COLUMN revision INTEGER NOT NULL DEFAULT 0;
CREATE TABLE search_pending (entity_type TEXT NOT NULL, entity_id TEXT NOT NULL, PRIMARY KEY(entity_type, entity_id));
INSERT OR IGNORE INTO search_pending SELECT 'note', id FROM notes;
CREATE TRIGGER search_notes_insert AFTER INSERT ON notes BEGIN
  INSERT OR IGNORE INTO search_pending VALUES ('note', NEW.id);
  INSERT OR IGNORE INTO search_pending SELECT 'db_record', id FROM db_records WHERE note_id = NEW.id;
END;
CREATE TRIGGER search_notes_update AFTER UPDATE ON notes BEGIN
  INSERT OR IGNORE INTO search_pending VALUES ('note', NEW.id);
  INSERT OR IGNORE INTO search_pending SELECT 'db_record', id FROM db_records WHERE note_id = NEW.id;
END;
CREATE TRIGGER search_notes_delete AFTER DELETE ON notes BEGIN
  INSERT OR IGNORE INTO search_pending VALUES ('note', OLD.id);
  INSERT OR IGNORE INTO search_pending SELECT 'db_record', id FROM db_records WHERE note_id = OLD.id;
END;
INSERT OR IGNORE INTO search_pending SELECT 'db_record', id FROM db_records;
CREATE TRIGGER search_db_records_insert AFTER INSERT ON db_records BEGIN
  INSERT OR IGNORE INTO search_pending VALUES ('db_record', NEW.id);
END;
CREATE TRIGGER search_db_records_update AFTER UPDATE ON db_records BEGIN
  INSERT OR IGNORE INTO search_pending VALUES ('db_record', NEW.id);
END;
CREATE TRIGGER search_db_records_delete AFTER DELETE ON db_records BEGIN
  INSERT OR IGNORE INTO search_pending VALUES ('db_record', OLD.id);
END;
INSERT OR IGNORE INTO search_pending SELECT 'idea', id FROM ideas;
CREATE TRIGGER search_ideas_insert AFTER INSERT ON ideas BEGIN
  INSERT OR IGNORE INTO search_pending VALUES ('idea', NEW.id);
END;
CREATE TRIGGER search_ideas_update AFTER UPDATE ON ideas BEGIN
  INSERT OR IGNORE INTO search_pending VALUES ('idea', NEW.id);
END;
CREATE TRIGGER search_ideas_delete AFTER DELETE ON ideas BEGIN
  INSERT OR IGNORE INTO search_pending VALUES ('idea', OLD.id);
END;
INSERT OR IGNORE INTO search_pending SELECT 'experiment', id FROM experiments;
CREATE TRIGGER search_experiments_insert AFTER INSERT ON experiments BEGIN
  INSERT OR IGNORE INTO search_pending VALUES ('experiment', NEW.id);
END;
CREATE TRIGGER search_experiments_update AFTER UPDATE ON experiments BEGIN
  INSERT OR IGNORE INTO search_pending VALUES ('experiment', NEW.id);
END;
CREATE TRIGGER search_experiments_delete AFTER DELETE ON experiments BEGIN
  INSERT OR IGNORE INTO search_pending VALUES ('experiment', OLD.id);
END;
CREATE TRIGGER search_fields_insert AFTER INSERT ON db_fields BEGIN
  INSERT OR IGNORE INTO search_pending SELECT 'db_record', id FROM db_records WHERE database_id = NEW.database_id;
END;
CREATE TRIGGER search_snapshots_insert AFTER INSERT ON snapshots WHEN NEW.target_type = 'experiment' BEGIN
  INSERT OR IGNORE INTO search_pending VALUES ('experiment', NEW.target_id);
END;
CREATE TRIGGER search_fields_update AFTER UPDATE ON db_fields BEGIN
  INSERT OR IGNORE INTO search_pending SELECT 'db_record', id FROM db_records WHERE database_id = NEW.database_id;
END;
CREATE TRIGGER search_snapshots_update AFTER UPDATE ON snapshots WHEN NEW.target_type = 'experiment' BEGIN
  INSERT OR IGNORE INTO search_pending VALUES ('experiment', NEW.target_id);
END;
CREATE TRIGGER search_fields_delete AFTER DELETE ON db_fields BEGIN
  INSERT OR IGNORE INTO search_pending SELECT 'db_record', id FROM db_records WHERE database_id = OLD.database_id;
END;
CREATE TRIGGER search_snapshots_delete AFTER DELETE ON snapshots WHEN OLD.target_type = 'experiment' BEGIN
  INSERT OR IGNORE INTO search_pending VALUES ('experiment', OLD.target_id);
END;
INSERT OR IGNORE INTO search_pending SELECT entity_type, entity_id FROM index_docs WHERE entity_type IN ('note','db_record','idea','experiment');
