// Signing in: through an identity provider or GitHub (design/auth.md,
// section 5: `/login/<provider>` is the server's, not this page's), with
// the one-time code in the link `kiln ui` opens, or by pasting the admin
// token (design/rest-api.md, section 7). Every way, the server sets
// an HttpOnly cookie; no token stays in the page.
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { createFileRoute, useNavigate } from '@tanstack/react-router'
import { type FormEvent, useEffect, useRef, useState } from 'react'
import { ApiError, api, call } from '~/api/client'
import { providersQuery } from '~/api/queries'
import { Button } from '~/components/Button'
import { KilnMark } from '~/components/KilnMark'
import { ErrorPanel } from '~/components/Panels'
import { safeNext } from '~/lib/time'
import { Centered } from './__root'

interface LoginSearch {
  code?: string
  next?: string
  /** Why a sign-in through a provider failed: the server's code. */
  error?: string
  /** A change needed a recent sign-in (step-up): sign in again. */
  reauth?: boolean
}

export const Route = createFileRoute('/login')({
  validateSearch: (s: Record<string, unknown>): LoginSearch => {
    const out: LoginSearch = {}
    if (typeof s.code === 'string') out.code = s.code
    if (typeof s.next === 'string') out.next = s.next
    if (typeof s.error === 'string') out.error = s.error
    if (s.reauth === 1 || s.reauth === '1' || s.reauth === true) out.reauth = true
    return out
  },
  component: Login,
})

/** What the server's sign-in error codes mean. */
const providerErrors: Record<string, { title: string; text: string }> = {
  expired: {
    title: 'That sign-in expired',
    text: 'Sign-ins must finish within ten minutes, in the browser that started them. Try again.',
  },
  refused: {
    title: 'Sign-in was cancelled',
    text: "The identity provider didn't sign you in.",
  },
  failed: {
    title: "Couldn't sign you in",
    text: "The identity provider's answer wasn't valid. The server's log says why.",
  },
  disabled: {
    title: 'Your account is disabled',
    text: 'Ask a server admin to enable it.',
  },
  provider_unavailable: {
    title: "Couldn't reach the identity provider",
    text: 'Try again in a moment.',
  },
  unknown_provider: {
    title: 'No such sign-in provider',
    text: "The server isn't set up to sign in that way.",
  },
  reauth_failed: {
    title: "Couldn't confirm it's you",
    text: "The identity provider didn't ask you to sign in again. Try again; if it keeps happening, the provider may not support re-authentication.",
  },
}

function providerError(code: string) {
  return (
    providerErrors[code] ?? {
      title: "Couldn't sign you in",
      text: 'Something went wrong on the server. Try again.',
    }
  )
}

/** "GitHub", or the provider's name with a capital. */
function label(p: { name: string; kind: string }) {
  if (p.kind === 'github') return 'GitHub'
  return p.name.charAt(0).toUpperCase() + p.name.slice(1)
}

function Login() {
  const { code, next, error: providerFailure, reauth } = Route.useSearch()
  const navigate = useNavigate()
  const qc = useQueryClient()
  const providers = useQuery(providersQuery).data?.providers ?? []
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

  const failure = providerFailure ? providerError(providerFailure) : undefined
  const tokenForm = (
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
      <Button
        type="submit"
        variant={providers.length ? 'secondary' : 'primary'}
        disabled={busy}
        className="w-full justify-center"
      >
        {busy ? 'Signing in…' : 'Sign in with the token'}
      </Button>
    </form>
  )

  return (
    <Centered>
      <div className="mb-4 flex items-center gap-2">
        <KilnMark className="size-6" />
        <h1 className="font-semibold text-[17px]">Sign in to Kiln</h1>
      </div>
      {failure && !error && <ErrorPanel title={failure.title} error={failure.text} />}
      {reauth && !failure && !error && (
        <p className="text-secondary">
          That change needs a recent sign-in. Sign in again to continue.
        </p>
      )}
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
      {providers.length > 0 ? (
        <>
          <div className="space-y-2 pt-1">
            {providers.map((p) => (
              // A full page load: the server sends the browser on to the
              // provider.
              <a
                key={p.name}
                href={`/login/${encodeURIComponent(p.name)}?next=${encodeURIComponent(safeNext(next))}${reauth ? '&reauth=1' : ''}`}
                className="flex h-9 w-full items-center justify-center rounded-md bg-accent font-medium text-[13px] text-on hover:brightness-110"
              >
                Continue with {label(p)}
              </a>
            ))}
          </div>
          <details className="pt-3 text-secondary">
            <summary className="cursor-pointer text-[13px]">Other ways to sign in</summary>
            <p className="pt-2">
              Run <code className="font-mono text-primary">kiln ui</code> to open this page signed
              in, or paste the server's admin token.
            </p>
            {tokenForm}
          </details>
        </>
      ) : (
        <>
          <p className="text-secondary">
            Run <code className="font-mono text-primary">kiln ui</code> to open this page signed in,
            or paste the server's admin token.
          </p>
          {tokenForm}
        </>
      )}
    </Centered>
  )
}
