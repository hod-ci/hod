// Signing in (docs/design/rest-api.md, section 7): with the one-time code
// in the link `kiln ui` opens, or by pasting the admin token. Either way
// the server sets an HttpOnly cookie; the token never stays in the page.
import { useQueryClient } from '@tanstack/react-query'
import { createFileRoute, useNavigate } from '@tanstack/react-router'
import { type FormEvent, useEffect, useRef, useState } from 'react'
import { ApiError, api, call } from '~/api/client'
import { Button } from '~/components/Button'
import { ErrorPanel } from '~/components/Panels'
import { safeNext } from '~/lib/time'
import { Centered } from './__root'

interface LoginSearch {
  code?: string
  next?: string
}

export const Route = createFileRoute('/login')({
  validateSearch: (s: Record<string, unknown>): LoginSearch => {
    const out: LoginSearch = {}
    if (typeof s.code === 'string') out.code = s.code
    if (typeof s.next === 'string') out.next = s.next
    return out
  },
  component: Login,
})

function Login() {
  const { code, next } = Route.useSearch()
  const navigate = useNavigate()
  const qc = useQueryClient()
  // What failed, and whether it was the link's code or a pasted token: the
  // code leaves the address bar as soon as it's used.
  const [error, setError] = useState<{ error: unknown; via: 'code' | 'token' }>()
  const [busy, setBusy] = useState(false)
  const tried = useRef(false)

  const signIn = async (body: { code: string } | { token: string }) => {
    setBusy(true)
    setError(undefined)
    try {
      await call(api.POST('/api/v1/sessions', { body }))
      qc.clear()
      // `href`, not `to`: `next` is a whole path, with any search and hash.
      await navigate({ href: safeNext(next), replace: true })
    } catch (e) {
      setError({ error: e, via: 'code' in body ? 'code' : 'token' })
      setBusy(false)
    }
  }

  // The code from `kiln ui` works once: use it straight away, and take it
  // out of the address bar and history.
  useEffect(() => {
    if (!code || tried.current) return
    tried.current = true
    void navigate({ to: '/login', search: next ? { next } : {}, replace: true })
    void signIn({ code })
  })

  const submit = (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault()
    const token = new FormData(e.currentTarget).get('token')
    if (typeof token === 'string' && token.trim()) void signIn({ token: token.trim() })
  }

  return (
    <Centered>
      <div className="mb-4 flex items-center gap-2">
        <img src="/favicon.svg" alt="" className="size-6" />
        <h1 className="font-semibold text-[17px]">Sign in to Kiln</h1>
      </div>
      {error &&
        (error.error instanceof ApiError && error.error.status === 403 ? (
          <ErrorPanel
            title={error.via === 'code' ? 'That link has been used' : 'Wrong token'}
            error={
              error.via === 'code'
                ? 'Sign-in links work once, within a minute: run kiln ui again.'
                : "That isn't the server's admin token."
            }
          />
        ) : (
          <ErrorPanel error={error.error} />
        ))}
      <p className="text-secondary">
        Run <code className="font-mono text-primary">kiln ui</code> to open this page signed in, or
        paste the server's admin token.
      </p>
      <form onSubmit={submit} className="space-y-3 pt-2">
        <label className="block space-y-1">
          <span className="text-[13px] text-secondary">Admin token</span>
          <input
            name="token"
            type="password"
            autoComplete="off"
            spellCheck={false}
            className="h-9 w-full rounded-md border border-strong bg-surface px-3 font-mono text-[13px] outline-none focus:border-accent"
          />
        </label>
        <Button type="submit" variant="primary" disabled={busy} className="w-full justify-center">
          {busy ? 'Signing in…' : 'Sign in'}
        </Button>
      </form>
    </Centered>
  )
}
