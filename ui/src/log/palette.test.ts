import { expect, test } from 'vitest'
import { brighten, cssColor } from './palette'

test('basic colours follow the theme; the rest are computed or given', () => {
  expect(cssColor(1)).toBe('var(--ansi-1)')
  expect(cssColor(15)).toBe('var(--ansi-15)')
  expect(cssColor(16)).toBe('#000000')
  expect(cssColor(196)).toBe('#ff0000')
  expect(cssColor(231)).toBe('#ffffff')
  expect(cssColor(232)).toBe('#080808')
  expect(cssColor(255)).toBe('#eeeeee')
  expect(cssColor('#3bc9db')).toBe('#3bc9db')
  expect(cssColor('red')).toBeNull()
  expect(cssColor('#fff;background:url(x)')).toBeNull()
  expect(cssColor(256)).toBeNull()
  expect(cssColor(null)).toBeNull()
  expect(brighten(2, true)).toBe(10)
  expect(brighten(2, false)).toBe(2)
  expect(brighten(100, true)).toBe(100)
})
