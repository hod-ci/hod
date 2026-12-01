import type { Schemas } from '~/api/client'

/** A user's identities for a table cell: "github · octocat, okta". */
export function identitiesText(ids: Schemas['Identity'][]): string {
  return ids.map((i) => (i.login ? `${i.provider} · ${i.login}` : i.provider)).join(', ')
}
