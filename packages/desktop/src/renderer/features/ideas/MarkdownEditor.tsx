import { useState, type ReactNode } from 'react'
import ReactMarkdown from 'react-markdown'
import rehypeKatex from 'rehype-katex'
import remarkGfm from 'remark-gfm'
import remarkMath from 'remark-math'

import { htmlSource } from '@researchos/shared'
import { DocumentBody, type DocumentProps } from '../html/DocumentBody'
import { Card, Segmented } from '../../design/components'
import { useT } from '../../i18n'
import styles from './ideas.module.css'

import 'katex/dist/katex.min.css'

export interface MarkdownEditorProps {
  readonly label: string
  readonly value: string
  readonly onChange: (value: string) => void
  readonly placeholder?: string
  readonly rows?: number
  readonly readOnly?: boolean
  readonly footer?: ReactNode
  readonly onSave?: DocumentProps['onSave']
  readonly onEditingChange?: DocumentProps['onEditingChange']
  readonly onCreate?: DocumentProps['onCreate']
}

/**
 * Description editor: segmented Markdown source / preview, with GFM and
 * KaTeX. Raw HTML is never enabled, so stored text cannot inject markup.
 */
export function MarkdownEditor({
  label,
  value,
  onChange,
  placeholder,
  rows = 14,
  readOnly = false,
  footer,
  onSave,
  onCreate,
  onEditingChange
}: MarkdownEditorProps): JSX.Element {
  const t = useT()
  const [mode, setMode] = useState<'source' | 'preview'>('source')

  return (
    <Card
      title={label}
      actions={
        htmlSource(value) === null && (
          <Segmented
            label={t('pages.ideas.desc_label')}
            items={[
              { id: 'source', label: t('pages.ideas.desc_source') },
              { id: 'preview', label: t('pages.ideas.desc_preview') }
            ]}
            value={mode}
            onChange={(id) => setMode(id as 'source' | 'preview')}
          />
        )
      }
      footer={footer}
    >
      <DocumentBody
        idea
        value={value}
        readOnly={readOnly}
        onChange={onChange}
        onCreate={onCreate}
        onSave={onSave}
        onEditingChange={onEditingChange}
      >
        {mode === 'source' ? (
          <textarea
            className={styles.textarea}
            rows={rows}
            value={value}
            placeholder={placeholder}
            readOnly={readOnly}
            aria-label={label}
            onChange={(event) => onChange(event.target.value)}
          />
        ) : value.trim() === '' ? (
          <p className={styles.muted}>{t('pages.ideas.description_empty')}</p>
        ) : (
          <div className={styles.markdownBody}>
            <ReactMarkdown remarkPlugins={[remarkGfm, remarkMath]} rehypePlugins={[rehypeKatex]}>
              {value}
            </ReactMarkdown>
          </div>
        )}
      </DocumentBody>
    </Card>
  )
}
