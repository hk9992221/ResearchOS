export type WritingSourceKind = 'paper' | 'note' | 'evidence' | 'run' | 'experiment' | 'matrix' | 'chart'

export interface WritingSource {
  kind: WritingSourceKind
  id: string
  version?: string
  excerpt?: string
  ideaId?: string
  snapshotId?: string
  pageNo?: number
  annotationId?: string
  paperId?: string
  columnId?: string
  file?: string
  metrics?: string[]
}

export interface WritingRequest {
  version: 1
  projectId: string
  section: string
  goal: string
  language: string
  output: 'markdown' | 'latex'
  target?: { noteId: string; baseHash: string; heading: string }
  sources: WritingSource[]
}
