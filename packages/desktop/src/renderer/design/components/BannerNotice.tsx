import { createContext, useLayoutEffect, useRef, useState, type ReactNode } from 'react'
import { createPortal } from 'react-dom'
import { pushToast, useToastStore, type ToastTone } from '../../state/toasts'

export const ToastHostContext = createContext(false)

interface Props {
  tone: ToastTone
  title?: string
  children?: ReactNode
  action?: ReactNode
}

/** Keep repeated renders of a state-based notice separate from new user actions. */
export function BannerNotice({ tone, title, children, action }: Props) {
  const text = typeof children === 'string' || typeof children === 'number' ? String(children) : ''
  const rich = action != null || (children != null && typeof children !== 'boolean' && !text && children !== '')
  const [slot, setSlot] = useState<HTMLDivElement | null>(null)
  const previous = useRef<string | undefined>(undefined)

  useLayoutEffect(() => {
    const key = JSON.stringify([tone, title, text])
    if (!rich) {
      if (key === previous.current || (!title && !text)) return
      previous.current = key
      const heading = title || text
      const message = title && text ? text : undefined
      if (tone !== 'success' && useToastStore.getState().toasts.some(item =>
        !item.slot && !item.action && item.tone === tone && item.title === heading && item.message === message
      )) return
      pushToast({ tone, title: heading, message })
      return
    }

    // Keep controls in their original React tree so callbacks, context and
    // disabled states stay current. Never leave a live action after navigation.
    previous.current = undefined
    let node: HTMLDivElement | null = null
    const id = pushToast({ tone, title: title ?? '', slot: element => {
      node = element
      setSlot(element)
    } })
    return () => {
      const message = node?.firstElementChild?.textContent?.trim() || text
      useToastStore.setState(state => ({
        toasts: state.toasts.flatMap(item => item.id !== id ? [item]
          : !node || (!title && !message) ? [] : [{ id, tone, title: title || message, message: title ? message : undefined }])
      }))
    }
  }, [tone, title, text, rich])

  return rich && slot ? createPortal(<><div>{children}</div>{action}</>, slot) : null
}
