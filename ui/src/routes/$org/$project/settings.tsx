// A project's settings, for those who manage it (design/auth.md, phase A4):
// whether it is public, and who has a role of their own on it.
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { createFileRoute } from '@tanstack/react-router'
import { UserMinus } from 'lucide-react'
import { useState } from 'react'
import { useOrgRole, useProjectRole, useSession } from '~/api/access'
import { api, call, type Schemas } from '~/api/client'
import { membersQuery, orgQuery, projectMembersQuery, projectsQuery } from '~/api/queries'
import { isReauth } from '~/api/reauth'
import { Button } from '~/components/Button'
import { Dialog } from '~/components/Dialog'
import { Section, Select, Switch, Table, Td } from '~/components/Form'
import { PageTitle } from '~/components/PageHeader'
import { EmptyState, ErrorPanel, NotAllowed } from '~/components/Panels'
import { ProjectTabs } from '~/components/ProjectTabs'
import { hasOrgRole, hasProjectRole, needsProjectRole, type ProjectRole } from '~/lib/access'
import { identitiesText } from '~/lib/identities'

export const Route = createFileRoute('/$org/$project/settings')({
  component: ProjectSettings,
})

function ProjectSettings() {
  const { org, project } = Route.useParams()
  const { loading } = useSession()
  const role = useProjectRole(org, project)
  const projects = useQuery(projectsQuery(org))
  return (
    <div className="space-y-5">
      <header className="space-y-4">
        <PageTitle kind="project" name={project} />
        <ProjectTabs org={org} project={project} />
      </header>
      {loading || projects.isPending ? null : !hasProjectRole(role, 'manage') ? (
        <NotAllowed need={needsProjectRole('manage', project, org)} />
      ) : (
        <>
          <Visibility org={org} project={project} />
          <ProjectMembers org={org} project={project} />
        </>
      )}
    </div>
  )
}

function Visibility({ org, project }: { org: string; project: string }) {
  const qc = useQueryClient()
  const p = useQuery(projectsQuery(org)).data?.projects.find((x) => x.name === project)
  const [asking, setAsking] = useState<boolean>()
  const save = useMutation({
    mutationFn: (pub: boolean) =>
      call(
        api.PATCH('/api/v1/orgs/{org}/projects/{project}', {
          params: { path: { org, project } },
          body: { public: pub },
        }),
      ),
    onSuccess: () => setAsking(undefined),
    onSettled: () => qc.invalidateQueries({ queryKey: projectsQuery(org).queryKey }),
  })
  if (!p) return null
  return (
    <Section
      title="Visibility"
      description="A public project's runs, job graphs, logs and job files can be read by anyone, signed in or not. Its secrets, settings and members never are, and only people with a role can start or change anything."
    >
      <Switch
        checked={p.public ?? false}
        label={p.public ? 'Public' : 'Private: only the org and people given a role'}
        onChange={(on) => setAsking(on)}
      />
      {save.error && !isReauth(save.error) && <ErrorPanel error={save.error} title="Not changed" />}
      <Dialog
        open={asking !== undefined}
        onOpenChange={(open) => {
          if (!open) setAsking(undefined)
        }}
        title={asking ? `Make ${project} public?` : `Make ${project} private?`}
      >
        <p className="text-secondary">
          {asking
            ? 'Anyone with the link will see its runs, logs and job files, including logs of runs from before. Check that no log prints anything secret.'
            : 'Only members of the org and people given a role will see it. Open pages of people without a role close.'}
        </p>
        <div className="flex justify-end gap-2 pt-4">
          <Button onClick={() => setAsking(undefined)}>Cancel</Button>
          <Button
            variant="primary"
            disabled={save.isPending}
            onClick={() => asking !== undefined && save.mutate(asking)}
          >
            {asking ? 'Make public' : 'Make private'}
          </Button>
        </div>
      </Dialog>
    </Section>
  )
}

const projectRank: Record<ProjectRole, number> = { read: 0, run: 1, manage: 2 }

function ProjectMembers({ org, project }: { org: string; project: string }) {
  const qc = useQueryClient()
  const q = useQuery(projectMembersQuery(org, project))
  // Owners can list the org's members to add one; others manage who's here.
  const orgRole = useOrgRole(org)
  const members = useQuery({ ...membersQuery(org), enabled: hasOrgRole(orgRole, 'owner') })
  const orgSettings = useQuery(orgQuery(org))
  const fallback = orgSettings.data?.default_project_role
  const [adding, setAdding] = useState('')
  const refresh = () =>
    qc.invalidateQueries({ queryKey: projectMembersQuery(org, project).queryKey })
  const set = useMutation({
    mutationFn: ({ user, role }: { user: string; role: ProjectRole }) =>
      call(
        api.PUT('/api/v1/orgs/{org}/projects/{project}/members/{user}', {
          params: { path: { org, project, user } },
          body: { role },
        }),
      ),
    onSuccess: () => setAdding(''),
    onSettled: refresh,
  })
  const remove = useMutation({
    mutationFn: (user: string) =>
      call(
        api.DELETE('/api/v1/orgs/{org}/projects/{project}/members/{user}', {
          params: { path: { org, project, user } },
        }),
      ),
    onSettled: refresh,
  })
  const error = set.error ?? remove.error
  const here = new Set(q.data?.members.map((m) => m.user))
  const addable = (members.data?.members ?? []).filter(
    (m: Schemas['OrgMember']) => !here.has(m.user) && m.role !== 'owner',
  )
  return (
    <Section
      title="People with their own role"
      description={
        <>
          Members of the org get its default project role
          {fallback ? ` (${fallback})` : ''} here; viewers read. A role given here raises that,
          never lowers it.
        </>
      }
    >
      {error && !isReauth(error) && <ErrorPanel error={error} title="Not changed" />}
      {q.error ? (
        <ErrorPanel error={q.error} />
      ) : q.data && q.data.members.length === 0 ? (
        <EmptyState title="Nobody has a role of their own here" />
      ) : q.data ? (
        <Table head={['Name', 'Signs in with', 'Role', '']}>
          {q.data.members.map((m) => (
            <tr key={m.user}>
              <Td className="font-medium">{m.name}</Td>
              <Td className="text-secondary">{identitiesText(m.identities ?? []) || '—'}</Td>
              <Td>
                <div className="flex items-center gap-2">
                  <Select
                    aria-label={`${m.name}'s role on ${project}`}
                    value={m.role}
                    onChange={(e) =>
                      set.mutate({ user: m.user, role: e.target.value as ProjectRole })
                    }
                  >
                    <option value="read">read</option>
                    <option value="run">run</option>
                    <option value="manage">manage</option>
                  </Select>
                  {fallback && projectRank[m.role] <= projectRank[fallback] && (
                    <span className="text-[12px] text-faint">
                      no more than the default ({fallback}) for members
                    </span>
                  )}
                </div>
              </Td>
              <Td className="text-right">
                <Button
                  variant="ghost"
                  aria-label={`Take ${m.name}'s role away`}
                  icon={<UserMinus size={14} aria-hidden />}
                  onClick={() => remove.mutate(m.user)}
                />
              </Td>
            </tr>
          ))}
        </Table>
      ) : null}
      {addable.length > 0 && (
        <div className="flex items-center gap-2">
          <Select
            aria-label="Member to add"
            value={adding}
            onChange={(e) => setAdding(e.target.value)}
          >
            <option value="">Give a member a role…</option>
            {addable.map((m) => (
              <option key={m.user} value={m.user}>
                {m.name} ({m.role})
              </option>
            ))}
          </Select>
          <Button
            disabled={adding === '' || set.isPending}
            onClick={() => set.mutate({ user: adding, role: 'manage' })}
          >
            Give manage
          </Button>
          <Button
            disabled={adding === '' || set.isPending}
            onClick={() => set.mutate({ user: adding, role: 'run' })}
          >
            Give run
          </Button>
        </div>
      )}
    </Section>
  )
}
