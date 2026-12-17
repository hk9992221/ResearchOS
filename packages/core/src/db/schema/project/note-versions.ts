import { index, integer, sqliteTable, text } from 'drizzle-orm/sqlite-core'
import { notes } from './core'

export const noteVersions = sqliteTable(
  'note_versions',
  {
    id: integer('id').primaryKey({ autoIncrement: true }),
    noteId: text('note_id').notNull().references(() => notes.id, { onDelete: 'cascade' }),
    markdown: text('markdown').notNull(),
    savedAt: text('saved_at').notNull()
  },
  (table) => [index('idx_note_versions_note').on(table.noteId, table.id)]
)
