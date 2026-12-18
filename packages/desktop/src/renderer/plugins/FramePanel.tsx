import { useId, useState, type ReactNode } from 'react'
import { ChevronDown } from 'lucide-react'

import styles from './PluginFrame.module.css'

/** Preserve the iframe browsing context and its MessagePort when folded. */
export function FramePanel({ title, children }: { title: string; children: ReactNode }): JSX.Element {
  const id = useId()
  const [expanded, setExpanded] = useState(true)
  return (
    <>
      <button
        type="button"
        className={styles.toggle}
        aria-expanded={expanded}
        aria-controls={id}
        onClick={() => setExpanded((value) => !value)}
      >
        <ChevronDown size={15} aria-hidden="true" />
        <span>{title}</span>
      </button>
      <div id={id} hidden={!expanded} className={styles.content}>
        {children}
      </div>
    </>
  )
}
