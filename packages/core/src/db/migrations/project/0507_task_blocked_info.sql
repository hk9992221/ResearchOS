ALTER TABLE tasks ADD COLUMN blocked_info TEXT NOT NULL DEFAULT '{}';
CREATE TABLE weekly_plan_applications (
  report_id TEXT NOT NULL,
  version TEXT NOT NULL,
  request TEXT NOT NULL,
  result TEXT NOT NULL,
  PRIMARY KEY(report_id, version)
);