import type { CommandMap, CommandValidator } from '@researchos/shared'
import type { LiteratureModule } from '@researchos/core/modules/literature/index'
import {
  literatureValidators,
  type LiteratureChannel
} from '@researchos/core/validation/literature'

import type { CommandRouter } from '../router'

export interface LiteratureHandlerDeps {
  /**
   * The workspace-scoped literature service. It is stateless per call; every
   * command names its project, and archived state is enforced by the service.
   */
  module(): LiteratureModule
  pickFolder(): Promise<string | null>
}

/**
 * Registers all `literature.*` IPC commands. The router validates with the zod
 * schema from `@researchos/core/validation/literature`; AppError passes through
 * unchanged and unexpected errors get a trace id there.
 */
export function registerLiteratureHandlers(router: CommandRouter, deps: LiteratureHandlerDeps): void {
  function register<C extends LiteratureChannel>(
    channel: C,
    handler: (
      request: CommandMap[C]['req']
    ) => Promise<CommandMap[C]['res']> | CommandMap[C]['res']
  ): void {
    router.registerHandler(
      channel,
      literatureValidators[channel] as CommandValidator<CommandMap[C]['req']>,
      (request) => handler(request)
    )
  }

  register('literature.matrix.get', request => deps.module().matrix.get(request))
  register('literature.overview.comparison', request => deps.module().matrix.comparison(request))
  register('literature.matrix.configure', request => deps.module().matrix.configure(request))
  register('literature.matrix.save', request => deps.module().matrix.save(request))
  register('literature.matrix.extract', request => deps.module().matrix.extract(request))

  register('literature.library.organization', ({ projectId }) =>
    deps.module().library.organization(projectId))
  register('literature.library.organize', ({ projectId, paperIds, patch }) =>
    deps.module().library.organize(projectId, paperIds, patch))
  register('literature.library.saveSmart', ({ projectId, name, filters }) =>
    deps.module().library.saveSmart(projectId, name, filters))
  register('literature.library.deleteSmart', ({ projectId, id }) =>
    deps.module().library.deleteSmart(projectId, id))
  register('literature.library.merge', ({ projectId, primaryId, otherIds }) =>
    deps.module().library.merge(projectId, primaryId, otherIds))
  register('literature.library.unmerge', ({ projectId, paperId }) =>
    deps.module().library.unmerge(projectId, paperId))
  register('literature.library.duplicates', ({ projectId }) =>
    deps.module().library.duplicates(projectId))
  register('literature.library.parseBib', ({ text, format }) =>
    deps.module().library.parseBib(text, format))
  register('literature.library.importEntries', ({ projectId, entries, folderId }) =>
    deps.module().library.importEntries(projectId, entries, folderId))
  register('literature.library.metadata', ({ projectId, paperId }) =>
    deps.module().library.metadata(projectId, paperId))
  register('literature.library.updateEntry', ({ projectId, paperId, entry }) =>
    deps.module().library.updateEntry(projectId, paperId, entry))
  register('literature.library.discover', ({ kind, value }) =>
    deps.module().library.discover(kind, value))
  register('literature.library.subscriptionResults', ({ projectId }) => deps.module().library.subscriptionResults(projectId))
  register('literature.library.subscriptionState', ({ projectId, resultId, read, disposition }) =>
    deps.module().library.subscriptionState(projectId, resultId, { read, disposition }))
  register('literature.library.subscriptionSeen', ({ projectId, batch }) => deps.module().library.subscriptionSeen(projectId, batch))
  register('literature.library.subscriptions', ({ projectId }) =>
    deps.module().library.subscriptions(projectId))
  register('literature.library.subscribe', ({ projectId, kind, value }) =>
    deps.module().library.subscribe(projectId, kind, value))
  register('literature.library.unsubscribe', ({ projectId, id }) =>
    deps.module().library.unsubscribe(projectId, id))
  register('literature.library.refreshFeed', ({ projectId, id }) =>
    deps.module().library.refreshFeed(projectId, id))
  register('literature.library.watches', ({ projectId }) =>
    deps.module().library.watches(projectId))
  register('literature.library.watch', ({ projectId }) =>
    deps.module().library.watch(projectId, deps.pickFolder))
  register('literature.library.unwatch', ({ projectId, id }) =>
    deps.module().library.unwatch(projectId, id))

  register('literature.zotero.status', () => deps.module().zoteroStatus())
  register('literature.zotero.libraries', () => deps.module().zoteroLibraries())
  register('literature.zotero.collections', (request) =>
    deps.module().zoteroCollections(request.libraryId)
  )
  register('literature.zotero.items', (request) => deps.module().zoteroItems(request))

  register('literature.folders.list', ({ projectId }) => deps.module().folders.list(projectId))
  register('literature.folders.create', ({ projectId, parentId, name }) =>
    deps.module().folders.create(projectId, parentId, name)
  )
  register('literature.folders.update', ({ projectId, id, ...patch }) =>
    deps.module().folders.update(projectId, id, patch)
  )
  register('literature.folders.delete', ({ projectId, id }) => deps.module().folders.delete(projectId, id))
  register('literature.folders.file', (request) => deps.module().folders.file(request))
  register('literature.folders.import', ({ projectId, folderId }) =>
    deps.module().importFolder(projectId, folderId, deps.pickFolder)
  )

  register('literature.import.preview', (request) =>
    deps.module().previewImport(request.projectId, request.selection)
  )
  register('literature.import.start', (request) =>
    deps.module().startImport(request.projectId, request.selection)
  )
  register('literature.import.report', (request) => deps.module().importReport(request.jobId))

  register('literature.papers.bibtex', (request) => deps.module().bibtex(request))
  register('literature.papers.list', (request) => deps.module().listPapers(request))
  register('literature.papers.get', (request) =>
    deps.module().getPaper(request.paperId, request.projectId)
  )
  register('literature.papers.link', (request) =>
    deps.module().linkPaper(request.projectId, request.paperId)
  )
  register('literature.papers.unlink', (request) =>
    deps.module().unlinkPaper(request.projectId, request.paperId)
  )

  register('literature.paperNote.get', (request) =>
    deps.module().getPaperNote(request.projectId, request.paperId)
  )
  register('literature.paperNote.create', (request) =>
    deps.module().createPaperNote(request.projectId, request.paperId)
  )
  register('literature.paperNote.saveFields', (request) =>
    deps.module().savePaperNoteFields(
      request.projectId,
      request.paperId,
      { fields: request.fields, ...(request.title === undefined ? {} : { title: request.title }) },
      request.expectedUpdatedAt
    )
  )
  register('literature.paperNote.saveBody', (request) => {
    const saved = deps
      .module()
      .savePaperNoteBody(
        request.projectId,
        request.paperId,
        request.markdown,
        request.baseHash
      )
    return { fileHash: saved.fileHash, savedAt: saved.savedAt }
  })

  register('literature.overview.get', (request) => deps.module().getOverview(request.projectId))
  register('literature.overview.save', (request) => {
    const saved = deps
      .module()
      .saveOverview(request.projectId, request.markdown, request.baseHash)
    return { fileHash: saved.fileHash, savedAt: saved.savedAt }
  })

  register('literature.sync.check', (request) =>
    deps.module().syncCheck({
      ...(request.projectId === undefined ? {} : { projectId: request.projectId }),
      ...(request.paperIds === undefined ? {} : { paperIds: request.paperIds })
    })
  )
  register('literature.sync.apply', (request) =>
    deps.module().syncApply(request.projectId, request.decisions)
  )
  register('literature.sync.refreshMetadata', (request) =>
    deps.module().startRefreshMetadata({
      ...(request.projectId === undefined ? {} : { projectId: request.projectId }),
      ...(request.paperIds === undefined ? {} : { paperIds: request.paperIds })
    })
  )

  register('literature.annotations.create', (request) =>
    deps.module().createAnnotation(request.projectId, request.paperId, request.annotation)
  )
  register('literature.annotations.list', (request) =>
    deps.module().listAnnotations(request.projectId, request.paperId)
  )
  register('literature.annotations.update', (request) =>
    deps.module().updateAnnotation(request.projectId, request.annotationId, {
      ...(request.quote === undefined ? {} : { quote: request.quote }),
      ...(request.color === undefined ? {} : { color: request.color }),
      ...(request.noteId === undefined ? {} : { noteId: request.noteId }),
      ...(request.evidenceId === undefined ? {} : { evidenceId: request.evidenceId })
    })
  )
  register('literature.annotations.delete', (request) =>
    deps.module().deleteAnnotation(request.projectId, request.annotationId)
  )
}
