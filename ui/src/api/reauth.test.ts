import { expect, it } from 'vitest'
import { ApiError } from './client'
import { isReauth, reauthUrl } from './reauth'

it('signs in again through the session provider, then comes back', () => {
  expect(reauthUrl('okta', '/acme/settings?x=1')).toBe(
    '/login/okta?reauth=1&next=%2Facme%2Fsettings%3Fx%3D1',
  )
  expect(reauthUrl(null, '/acme')).toBe('/login?reauth=1&next=%2Facme')
})

it('tells step-up apart from a session that ended', () => {
  const problem = (code?: string) => ({
    type: 'about:blank',
    title: 'Unauthorized',
    status: 401,
    detail: 'x',
    ...(code ? { code } : {}),
  })
  expect(isReauth(new ApiError(401, problem('reauth')))).toBe(true)
  expect(isReauth(new ApiError(401, problem()))).toBe(false)
  expect(isReauth(new ApiError(403, problem('reauth')))).toBe(false)
  expect(isReauth(new Error('x'))).toBe(false)
})
