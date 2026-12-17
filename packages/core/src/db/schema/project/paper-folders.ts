import { sql } from 'drizzle-orm'
import { foreignKey, index, primaryKey, sqliteTable, text, uniqueIndex, type AnySQLiteColumn } from 'drizzle-orm/sqlite-core'
import { projectPapers } from './core'

export const paperFolders = sqliteTable(
  'paper_folders',
  {
    id: text('id').primaryKey(),
    parentId: text('parent_id').references((): AnySQLiteColumn => paperFolders.id, { onDelete: 'cascade' }),
    name: text('name').notNull(),
    nameKey: text('name_key').notNull()
  },
  (table) => [
    uniqueIndex('ux_paper_folders_sibling').on(table.parentId, table.nameKey),
    uniqueIndex('ux_paper_folders_root').on(table.nameKey).where(sql`parent_id IS NULL`)
  ]
)

export const paperFolderItems = sqliteTable(
  'paper_folder_items',
  {
    folderId: text('folder_id').notNull().references(() => paperFolders.id, { onDelete: 'cascade' }),
    projectId: text('project_id').notNull(),
    paperId: text('paper_id').notNull()
  },
  (table) => [
    primaryKey({ columns: [table.folderId, table.paperId] }),
    foreignKey({
      columns: [table.projectId, table.paperId],
      foreignColumns: [projectPapers.projectId, projectPapers.paperId]
    }).onDelete('cascade').onUpdate('cascade'),
    index('idx_paper_folder_items_paper').on(table.paperId)
  ]
)
