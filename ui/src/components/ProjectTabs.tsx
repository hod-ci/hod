// A project's tabs: shown only when there is more than its runs to see,
// which today means Settings for those who manage it (design/ui.md,
// section 5: tabs appear only for pages that exist; KIL-168 adds more).
import { useProjectRole } from '~/api/access'
import { hasProjectRole } from '~/lib/access'
import { Tabs } from './PageHeader'

export function ProjectTabs({ org, project }: { org: string; project: string }) {
  const role = useProjectRole(org, project)
  if (!hasProjectRole(role, 'manage')) return null
  return (
    <Tabs
      tabs={[
        { label: 'Runs', link: { to: '/$org/$project', params: { org, project } }, exact: true },
        { label: 'Settings', link: { to: '/$org/$project/settings', params: { org, project } } },
      ]}
    />
  )
}
