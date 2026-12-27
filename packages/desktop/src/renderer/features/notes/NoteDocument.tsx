import { useQueryClient } from '@tanstack/react-query'
import { useNavigate } from 'react-router-dom'
import { useT } from '../../i18n'
import { queryKeys } from '../../lib/query'
import { routeHref } from '../../routes'
import { DocumentBody, type DocumentProps } from '../html/DocumentBody'
import { rosAssetUrl } from '../literature/model'
import { notesApi } from './notes-api'

interface Props extends DocumentProps {
  projectId: string
  noteId?: string
}

/** Only return raster bytes from this note's managed attachment list. */
export function NoteDocument({ projectId, noteId, ...props }: Props) {
  const client = useQueryClient()
  const navigate = useNavigate()
  const t = useT()
  async function loadImage(path: string, signal: AbortSignal) {
    if (!noteId || !path.startsWith('../attachments/' + noteId + '/')) return null
    const files = await client.fetchQuery({
      queryKey: ['notes', projectId, 'attachments', noteId],
      queryFn: () => notesApi.attachments(projectId, noteId),
      staleTime: 10000
    })
    const item = files.find(
      (file) => file.noteId === noteId && path === '../attachments/' + noteId + '/' + file.fileName
    )
    if (
      !item ||
      signal.aborted ||
      item.bytes > 10 * 1024 * 1024 ||
      /[\\/]/.test(item.fileName) ||
      item.fileName === '..' ||
      item.relativePath !== 'projects/' + projectId + '/attachments/' + noteId + '/' + item.fileName ||
      !/^image\/(png|jpeg|gif|webp)$/.test(item.contentType ?? '')
    )
      return null
    const response = await fetch(rosAssetUrl(item.relativePath), { signal })
    if (!response.ok) return null
    const data = await response.blob()
    if (data.size !== item.bytes) return null
    return new Promise<string | null>((resolve) => {
      const reader = new FileReader()
      reader.onload = () => resolve(typeof reader.result === 'string' ? reader.result : null)
      reader.onerror = () => resolve(null)
      reader.readAsDataURL(data.slice(0, data.size, item.contentType!))
    })
  }
  return (
    <DocumentBody
      key={projectId + ':' + noteId}
      {...props}
      image={noteId ? loadImage : undefined}
      onCreate={
        props.readOnly
          ? undefined
          : async (body, title) => {
              if (props.onSave && (await props.onSave()) === false) throw Error(t('html.save_error'))
              const created = await notesApi.create(projectId, { title, kind: 'scratchpad', bodyMd: body })
              await client.invalidateQueries({ queryKey: queryKeys.notes.all(projectId) })
              const href = routeHref('note', { projectId, entityId: created.id })
              if (href) navigate(href)
            }
      }
    />
  )
}
