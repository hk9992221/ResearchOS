import ReactMarkdown from 'react-markdown'
import remarkGfm from 'remark-gfm'
import styles from './Marketplace.module.css'

/** Untrusted package text. No active HTML, embedded requests or local file links. */
export default function PluginReadme({ source, repo }: { source: string; repo?: string | null }) {
  return <article className={styles.markdown}>
    <ReactMarkdown skipHtml remarkPlugins={[remarkGfm]} components={{
      img: ({ alt }) => alt ? <span>{alt}</span> : null,
      a: ({ href, children }) => {
        if (!href || href.startsWith('#')) return <>{children}</>
        try {
          const url = new URL(href, repo ? 'https://github.com/' + repo + '/blob/HEAD/' : undefined)
          if (url.protocol === 'https:') {
            return <a href={url.href} target="_blank" rel="noreferrer">{children}</a>
          }
        } catch { /* Retain the label for unsupported paths. */ }
        return <>{children}</>
      }
    }}>{source}</ReactMarkdown>
  </article>
}
