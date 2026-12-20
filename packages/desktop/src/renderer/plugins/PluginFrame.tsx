import { useCallback, useEffect, useRef, useState } from 'react'

import type { PluginEvent, PluginFrameTheme, PluginHostEvent } from '@researchos/shared'

import { usePanelActivation } from './usePanelActivation'
import { FramePanel } from './FramePanel'
import styles from './PluginFrame.module.css'
import { createPluginFrameBridge, pluginFrameUrl, type PluginFrameBridge } from './bridge'

export interface PluginFrameProps {
  readonly pluginId: string
  readonly entry: string
  readonly panelId?: string
  readonly title?: string
  readonly locale?: string
  readonly theme?: PluginFrameTheme
  readonly initialHeight?: number
  /** Requests from the iframe; the caller routes them through `plugins.rpc.call`. */
  readonly invoke: (method: string, params: unknown) => Promise<unknown>
  readonly events?: Array<PluginHostEvent | PluginEvent>
  readonly onError?: (error: unknown) => void
}

/**
 * Sandboxed custom-panel host. `renderer.js` runs inside an opaque-origin iframe
 * with `allow-scripts` only; it cannot read the host DOM, cookies, Node or
 * `window.researchos`. The host renders the frame and owns the bridge.
 */
export function PluginFrame(props: PluginFrameProps): JSX.Element {
  return <MountedFrame key={JSON.stringify([props.pluginId, props.panelId, props.entry])} {...props} />
}

function MountedFrame({
  panelId,
  pluginId,
  entry,
  title,
  locale,
  theme,
  initialHeight = 240,
  invoke,
  events = [],
  onError
}: PluginFrameProps): JSX.Element {
  const frameRef = useRef<HTMLIFrameElement>(null)
  const bridgeRef = useRef<PluginFrameBridge | null>(null)
  const invokeRef = useRef(invoke)
  invokeRef.current = invoke
  const eventsRef = useRef(events)
  eventsRef.current = events
  const deliveredRef = useRef(new WeakSet<object>())
  const [height, setHeight] = useState(initialHeight)
  const { ready, fallback, opened, handleError } = usePanelActivation(pluginId, panelId, onError)

  useEffect(() => {
    if (ready) return
    bridgeRef.current?.dispose()
    bridgeRef.current = null
    deliveredRef.current = new WeakSet()
  }, [ready])

  // Exactly one bridge per mounted frame; requests use the latest invoke while
  // the channel stays attached across ordinary re-renders.
  const handleLoad = useCallback(() => {
    const frame = frameRef.current
    if (frame === null) return
    bridgeRef.current?.dispose()
    const bridge = createPluginFrameBridge({
      pluginId,
      invoke: (method, params) => invokeRef.current(method, params),
      locale,
      theme,
      onResize: (_width, nextHeight) => {
        setHeight(Math.min(Math.max(nextHeight, 80), 1200))
      },
      onError: handleError
    })
    bridgeRef.current = bridge
    try {
      bridge.attach(frame)
      if (panelId !== undefined) {
        performance.measure?.(`plugin:${pluginId}:${panelId}:open`, { start: opened.current })
      }
      // The bridge only exists after load; replay the context/files events
      // that were queued while the iframe was booting.
      const delivered = deliveredRef.current
      for (const event of eventsRef.current) {
        if (delivered.has(event)) continue
        delivered.add(event)
        bridge.sendEvent(event)
      }
    } catch (error) {
      handleError(error)
    }
  }, [pluginId, panelId, locale, theme, handleError, opened])

  useEffect(
    () => () => {
      bridgeRef.current?.dispose()
      bridgeRef.current = null
    },
    []
  )

  useEffect(() => {
    const current = bridgeRef.current
    if (current === null) return
    const delivered = deliveredRef.current
    for (const event of events) {
      if (delivered.has(event)) continue
      delivered.add(event)
      current.sendEvent(event)
    }
  }, [events])

  return (
    <div className={styles.frameHost} data-plugin={pluginId}>
      <FramePanel key={`${pluginId}:${entry}`} title={title ?? pluginId}>
        {fallback}
        {ready && <iframe
          ref={frameRef}
          className={styles.frame}
          title={title ?? `Plugin ${pluginId}`}
          src={pluginFrameUrl(pluginId, entry)}
          sandbox="allow-scripts"
          referrerPolicy="no-referrer"
          height={height}
          onLoad={handleLoad}
        />}
      </FramePanel>
    </div>
  )
}