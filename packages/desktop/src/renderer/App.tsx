import { useEffect, useState } from 'react'
import { QueryClientProvider, type QueryClient } from '@tanstack/react-query'
import { HashRouter, Route, Routes } from 'react-router-dom'

import { ToastHost } from './app/Toasts'
import { AppShell, type AppShellProps } from './app/AppShell'
import { ThemeProvider, type ThemeMode } from './design/theme'
import WorkspaceWizard from './features/wizard/WorkspaceWizard'
import { I18nProvider, type LanguagePreference } from './i18n'
import { createQueryClient, wireAppEvents } from './lib/query'

export interface AppProps extends AppShellProps {
  /** Shared with a host that can switch workspaces outside the wizard. */
  readonly queryClient?: QueryClient
  /** Test/host seam; the stored preference is used otherwise. */
  readonly initialTheme?: ThemeMode
  readonly initialLanguage?: LanguagePreference
}

/**
 * App is the composition root of the renderer: language, appearance, the
 * query cache, app-event wiring, the hash router and the application shell.
 *
 * HashRouter is required because the packaged app loads from file://, where
 * the history API has no origin to resolve paths against. `/welcome` sits
 * outside the shell: it is the setup destination the workspace gate routes to
 * before any project can exist.
 */
export default function App({
  initialTheme,
  initialLanguage,
  queryClient: hostClient,
  ...shell
}: AppProps): JSX.Element {
  const [queryClient] = useState(() => hostClient ?? createQueryClient())

  useEffect(() => wireAppEvents(queryClient), [queryClient])

  return (
    <I18nProvider initialPreference={initialLanguage}>
      <ThemeProvider initialMode={initialTheme}>
        <QueryClientProvider client={queryClient}>
          <HashRouter>
            <ToastHost>
              <Routes>
                <Route path="/welcome" element={<WorkspaceWizard />} />
                <Route path="*" element={<AppShell {...shell} />} />
              </Routes>
            </ToastHost>
          </HashRouter>
        </QueryClientProvider>
      </ThemeProvider>
    </I18nProvider>
  )
}