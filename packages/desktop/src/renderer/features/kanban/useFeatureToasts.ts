import { useCallback } from 'react'
import { useT } from '../../i18n'
import { pushToast, pushUndoToast } from '../../state/toasts'

export type { ToastInput } from '../../state/toasts'

export function useFeatureToasts() {
  const t = useT()
  const undoable = useCallback(
    (title: string, onUndo: () => Promise<void>) => {
      pushUndoToast({ title, undoLabel: t('common.undo'), onUndo: () => void onUndo() })
    },
    [t]
  )

  return { notify: pushToast, undoable }
}
