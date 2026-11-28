import { expect, test } from 'claude-code/testing'
import type { RenderSurface } from 'claude-code'

import { parseServers, remember, touched, uiUrl } from './register'

const ok = (path: string, version: number) => JSON.stringify({ path, version, size: 1 })

test('put, append and delete on either server are recorded', () => {
  expect(touched('mcp__notelet__note_put', {}, ok('a/b.md', 3))).toEqual({
    server: 'notelet',
    path: 'a/b.md',
    version: 3,
    op: 'put',
  })
  expect(touched('mcp__notelet-local__note_append', {}, ok('j.md', 9))?.op).toBe('append')
  expect(touched('mcp__notelet-local__note_delete', {}, ok('x.md', 2))?.op).toBe('delete')
})

test('a plain get is not recorded, a get to_file is', () => {
  expect(touched('mcp__notelet__note_get', {}, ok('a.md', 1))).toBe(null)
  expect(touched('mcp__notelet-local__note_get', { to_file: 'a.md' }, ok('a.md', 1))?.op).toBe('get')
})

test('other tools, non-JSON and error-shaped answers are ignored', () => {
  expect(touched('mcp__other__note_put', {}, ok('a.md', 1))).toBe(null)
  expect(touched('mcp__notelet__note_list', {}, ok('a.md', 1))).toBe(null)
  expect(touched('mcp__notelet__note_put', {}, 'not json')).toBe(null)
  expect(touched('mcp__notelet__note_put', {}, JSON.stringify({ kind: 'Conflict' }))).toBe(null)
  expect(touched('mcp__notelet__note_put', {}, undefined)).toBe(null)
})

test('a configured server name is recorded, an unconfigured one is not', () => {
  const t = touched('mcp__beta__note_put', {}, ok('a.md', 1), ['notelet', 'beta'])
  expect(t?.server).toBe('beta')
  expect(touched('mcp__beta__note_put', {}, ok('a.md', 1))).toBe(null)
})

test('the /ui URL needs an entry and a base, and drops trailing slashes', () => {
  expect(uiUrl(undefined, 'a/b.md')).toBe(null)
  expect(uiUrl({ base: ' ' }, 'a/b.md')).toBe(null)
  // no space: the old shape, redirected by the server to the token's space
  expect(uiUrl({ base: 'http://127.0.0.1:8080/' }, 'a/b.md')).toBe('http://127.0.0.1:8080/ui/note/a/b.md')
  expect(uiUrl({ base: 'http://127.0.0.1:8080/', space: 'alpha' }, 'a/b.md')).toBe(
    'http://127.0.0.1:8080/ui/s/alpha/note/a/b.md',
  )
})

test('ui_servers: JSON or object, bad entries are dropped', () => {
  const json = '{"notelet":{"base":"http://h","space":"alpha"},"b":{"base":"http://h2"},"c":{"base":""},"d":{"base":"http://h","space":"Bad Name"},"e":3}'
  expect(parseServers(json)).toEqual({
    notelet: { base: 'http://h', space: 'alpha' },
    b: { base: 'http://h2' },
  })
  expect(parseServers({ x: { base: 'http://h' } })).toEqual({ x: { base: 'http://h' } })
  for (const bad of ['', 'not json', '[1]', 'null', undefined, 5]) expect(parseServers(bad)).toEqual({})
})

test('newest first, one entry per server and path', () => {
  let list = remember([], { server: 'notelet', path: 'a.md', version: 1, op: 'put' })
  list = remember(list, { server: 'notelet', path: 'b.md', version: 1, op: 'put' })
  list = remember(list, { server: 'beta', path: 'a.md', version: 5, op: 'put' })
  list = remember(list, { server: 'notelet', path: 'a.md', version: 2, op: 'append' })
  expect(list.map(n => `${n.server}:${n.path}@${n.version}`)).toEqual([
    'notelet:a.md@2',
    'beta:a.md@5',
    'notelet:b.md@1',
  ])
})

const BASE = 'http://127.0.0.1:8080'
// `notelet` has no space (old URL shape), `notelet-local` is in the space `beta`
const servers = (base: string) =>
  JSON.stringify({ notelet: { base }, 'notelet-local': { base, space: 'beta' } })
const answer = (text: string, isError?: boolean) => ({
  ref: { kind: 'text' },
  result: text,
  text,
  ...(isError ? { isError: true } : {}),
})
const notes = ($: any) => $.command.run({ command: 'notes', args: '' })

test('tool.call: an errored answer is not recorded, a successful one is', { options: { ui_servers: servers(BASE) } }, async ($, on) => {
  let isError = true
  on('tool.call', async () => answer(ok('a/b.md', 4), isError) as never)
  await $.tool.call({ tool: 'mcp__notelet__note_put', path: 'a/b.md' } as never)
  expect((await notes($)).text).toContain('No notelet note written')
  isError = false
  await $.tool.call({ tool: 'mcp__notelet-local__note_put', path: 'a/b.md' } as never)
  await $.tool.call({ tool: 'mcp__notelet__note_put', path: 'a/b.md' } as never)
  const out = (await notes($)).text as string
  expect(out).toContain('a/b.md@v4')
  // each server's link is built from its own entry, and the same path on two servers is two entries
  expect(out).toContain(`${BASE}/ui/s/beta/note/a/b.md`)
  expect(out).toContain(`${BASE}/ui/note/a/b.md`)
})

test('a server with no entry gets no link, whatever the others have', { options: { ui_servers: JSON.stringify({ notelet: { base: BASE, space: 'alpha' } }) } }, async ($, on) => {
  on('tool.call', async () => answer(ok('a/b.md', 1)) as never)
  await $.tool.call({ tool: 'mcp__notelet-local__note_put', path: 'a/b.md' } as never)
  const out = (await notes($)).text as string
  expect(out).toContain('a/b.md@v1')
  expect(out).not.toContain('http')
})

test('/notes on an empty list does not toggle the band', { options: { ui_servers: servers(BASE) } }, async ($, on) => {
  on('tool.call', async () => answer(ok('a.md', 1)) as never)
  await notes($)
  await $.tool.call({ tool: 'mcp__notelet__note_put', path: 'a.md' } as never)
  expect((await notes($)).text).toContain('band: all')
})

for (const surface of ['terminal', 'desktop'] as const satisfies readonly RenderSurface[]) {
  // the desktop surface draws only https: or http://localhost links
  const base = surface === 'desktop' ? 'http://localhost:8080' : BASE
  test(`AbovePrompt on ${surface}: nothing, then a link`, { options: { ui_servers: JSON.stringify({ notelet: { base, space: 'alpha' } }) } }, async ($, on) => {
    on('tool.call', async () => answer(ok('a/b.md', 2)) as never)
    // the engine's own drawing, beneath the plugin: what next(e) reaches
    on('ui.render', async ($$, e) => {
      const { Text } = $$.ui.resolve(e)
      return Text({ children: 'engine' }) as never
    })
    const target = {
      plugin: 'notelet-links',
      surface,
      component: 'AbovePrompt',
      props: { hasSurvey: false },
    } as never
    const empty = await ($.ui as any).mount(target)
    expect(await empty.find({ type: 'Link' })).toBe(undefined)
    expect(await empty.find({ text: 'engine' })).toBeDefined()
    await $.tool.call({ tool: 'mcp__notelet__note_put', path: 'a/b.md' } as never)
    const shown = await ($.ui as any).mount(target)
    const link = await shown.find({ type: 'Link' })
    expect(link?.props.href).toBe(`${base}/ui/s/alpha/note/a/b.md`)
  })
}
