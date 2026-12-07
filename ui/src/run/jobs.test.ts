import { expect, test } from 'vitest'
import { stepTag } from './jobs'

test('the step that ran out of memory is tagged, in a job that did', () => {
  const failed = { outcome: 'failure', exit_code: 101, reason: 'the kernel killed 1 process in …' }
  expect(stepTag(failed, 'oom')).toBe('out of memory')
  expect(stepTag({ outcome: 'failure', reason: '' }, 'oom')).toBeUndefined()
  expect(stepTag(failed, 'script')).toBeUndefined()
  // A step that couldn't run has a reason but no exit code.
  expect(stepTag({ outcome: 'failure', reason: 'dir: no such directory' }, 'oom')).toBeUndefined()
  expect(stepTag({ outcome: 'cached', reason: '' }, null)).toBe('cached')
  expect(stepTag({ outcome: 'success', reason: '' }, 'oom')).toBeUndefined()
})
