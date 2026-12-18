import { sql } from 'drizzle-orm'
import { check, foreignKey, index, integer, primaryKey, sqliteTable, text } from 'drizzle-orm/sqlite-core'
import { projectPapers } from './core'

export const matrixColumns = sqliteTable('literature_matrix_columns', {
  id: text('id').primaryKey().notNull(),
  name: text('name').notNull(),
  instruction: text('instruction').notNull(),
  position: integer('position').notNull()
})

export const matrixCells = sqliteTable('literature_matrix_cells', {
  projectId: text('project_id').notNull(),
  paperId: text('paper_id').notNull(),
  columnId: text('column_id').notNull().references(() => matrixColumns.id, { onDelete: 'cascade' }),
  content: text('content').notNull()
}, t => [
  primaryKey({ columns: [t.projectId, t.paperId, t.columnId] }),
  foreignKey({
    columns: [t.projectId, t.paperId],
    foreignColumns: [projectPapers.projectId, projectPapers.paperId]
  }).onUpdate('cascade').onDelete('cascade'),
  check('matrix_content', sql`json_valid(content)`),
  index('idx_matrix_column').on(t.columnId)
])
