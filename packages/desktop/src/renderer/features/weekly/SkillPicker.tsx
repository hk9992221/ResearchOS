import { useEffect, useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import type { WeeklySkillSet } from '@researchos/shared'

import { Banner, Button, SelectField, Skeleton } from '../../design/components'
import { useT } from '../../i18n'
import { weeklyApi, weeklyKeys } from './weekly-api'

export function defaultSkill(set: WeeklySkillSet) {
  return set.skills.find(skill => skill.id === set.default)
    ?? set.skills.find(skill => skill.source === 'builtin')
}

/** No override follows the workspace. The literal id "default" requests the built-in. */
export function useSkillSelection(open: boolean) {
  const [override, setOverride] = useState('')
  const query = useQuery({ queryKey: weeklyKeys.skills, queryFn: weeklyApi.skills, enabled: open })
  useEffect(() => {
    if (!open) setOverride('')
  }, [open])

  const selected = query.data && defaultSkill(query.data)
  const value = query.data?.skills.some(skill => skill.id === override)
    ? override : selected?.id
  return {
    query,
    defaultId: selected?.id,
    value,
    onChange: setOverride,
    skillId: value === selected?.id ? undefined : value
  }
}

export function SkillPicker({
  selection, disabled
}: {
  readonly selection: ReturnType<typeof useSkillSelection>
  readonly disabled: boolean
}): JSX.Element {
  const t = useT()
  const { query, value, defaultId, onChange } = selection
  if (query.isPending) return <Skeleton rows={1} />
  if (!query.data || !value) {
    return (
      <Banner
        tone="danger"
        title={t('pages.settings.skills.load_error')}
        action={<Button size="sm" onClick={() => void query.refetch()}>{t('shell.overview.error_retry')}</Button>}
      >
        {query.error?.message}
      </Banner>
    )
  }
  return (
    <SelectField
      label={t('pages.weekly_review.field_skill')}
      value={value}
      options={query.data.skills.map(skill => ({
        value: skill.id,
        label: skill.id === defaultId
          ? skill.name + ' ' + t('pages.weekly_review.skill_default_suffix')
          : skill.name
      }))}
      onChange={onChange}
      disabled={disabled}
    />
  )
}
