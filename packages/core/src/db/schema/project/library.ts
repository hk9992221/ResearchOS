import { sql } from 'drizzle-orm'
import { check, foreignKey, index, primaryKey, sqliteTable, text } from 'drizzle-orm/sqlite-core'
import { projectPapers } from './core'
import { paperFolders } from './paper-folders'

export const paperLibrary = sqliteTable('paper_library', {
  projectId: text('project_id').notNull(),
  paperId: text('paper_id').notNull(),
  readingStatus: text('reading_status').notNull().default('unread'),
  tags: text('tags').notNull().default('[]'),
  metadata: text('metadata')
}, (t) => [
  check('paper_library_status', sql`reading_status IN ('unread','reading','read','studied')`),
  check('paper_library_tags', sql`json_valid(tags)`),
  check('paper_library_metadata', sql`metadata IS NULL OR json_valid(metadata)`),
  primaryKey({ columns: [t.projectId, t.paperId] }),
  foreignKey({
    columns: [t.projectId, t.paperId],
    foreignColumns: [projectPapers.projectId, projectPapers.paperId]
  }).onUpdate('cascade').onDelete('cascade')
])

export const paperVersions = sqliteTable('paper_versions', {
  projectId: text('project_id').notNull(),
  paperId: text('paper_id').notNull(),
  primaryId: text('primary_id').notNull()
}, (t) => [
  check('paper_versions_distinct', sql`primary_id <> paper_id`),
  primaryKey({ columns: [t.projectId, t.paperId] }),
  ...[t.paperId, t.primaryId].map((col) => foreignKey({
    columns: [t.projectId, col],
    foreignColumns: [projectPapers.projectId, projectPapers.paperId]
  }).onUpdate('cascade').onDelete('cascade')),
  index('idx_paper_versions_primary').on(t.primaryId)
])

export const smartFolders = sqliteTable('smart_folders', {
  id: text('id').primaryKey(),
  name: text('name').notNull(),
  nameKey: text('name_key').notNull().unique(),
  folderId: text('folder_id').references(() => paperFolders.id, { onDelete: 'cascade' }),
  filters: text('filters').notNull()
}, () => [check('smart_folders_filters', sql`json_valid(filters)`)])
