import type { WeeklySkillSet } from '@researchos/shared'

import { SelectField } from '../../design/components'
import { useT } from '../../i18n'

export interface SkillPickerProps {
  readonly skills: WeeklySkillSet | undefined
  /** Empty string uses the workspace default. */
  readonly value: string
  readonly onChange: (skillId: string) => void
  readonly disabled?: boolean
  readonly hint?: string
}

export function SkillPicker({
  skills,
  value,
  onChange,
  disabled = false,
  hint
}: SkillPickerProps): JSX.Element {
  const t = useT()
  const defaultId = skills?.default || skills?.skills.find((skill) => skill.builtin)?.id
  const options = (skills?.skills ?? []).map((skill) => ({
    value: skill.id === defaultId ? '' : skill.id,
    label: skill.id === defaultId
      ? skill.name + ' ' + t('pages.weekly_review.skill_default_suffix')
      : skill.name
  }))
  return (
    <SelectField
      label={t('pages.weekly_review.field_skill')}
      value={value}
      options={options}
      onChange={onChange}
      disabled={disabled}
      hint={hint}
    />
  )
}
