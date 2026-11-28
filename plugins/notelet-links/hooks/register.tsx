import { atom, read, update } from 'claude-code'
import type { Register } from 'claude-code'

import type { Touched } from '../types'

const notes = atom({ plugin: 'notelet-links', key: 'notes' } as const, [] as readonly Touched[])
const isExpanded = atom({ plugin: 'notelet-links', key: 'isExpanded' } as const, false)

/** notelet MCP tools (`mcp__<server>__note_<op>`), by the server and the op they record. */
const TOOL = /^mcp__(.+?)__note_(put|append|get|delete)$/

/** The server names recorded without being configured. */
const DEFAULT_SERVERS: readonly string[] = ['notelet', 'notelet-local']

/** A space name, as notelet validates it. */
const SPACE = /^[a-z0-9][a-z0-9-]{0,31}$/

/** The browser view of one MCP server: where it is served and, optionally, which space. */
export type Server = { base: string; space?: string }

/** How many notes the band shows folded, and the most kept at all. */
const FOLDED = 3
const KEPT = 30

/**
 * The `ui_servers` setting: a JSON object from an MCP server name to
 * `{ "base": "<url without /ui>", "space": "<name>" }` (`space` optional).
 * An entry with no base, or with a space that is not a space name, is
 * dropped, so it never produces a link. Anything that is not such an object
 * gives no server at all.
 */
export function parseServers(raw: unknown): Record<string, Server> {
  let v: unknown = raw
  if (typeof v === 'string') {
    if (v.trim() === '') return {}
    try {
      v = JSON.parse(v)
    } catch {
      return {}
    }
  }
  const out: Record<string, Server> = {}
  if (typeof v !== 'object' || v === null || Array.isArray(v)) return out
  for (const [name, e] of Object.entries(v as Record<string, unknown>)) {
    if (typeof e !== 'object' || e === null) continue
    const { base, space } = e as { base?: unknown; space?: unknown }
    if (typeof base !== 'string' || base.trim() === '') continue
    if (space === undefined) out[name] = { base }
    else if (typeof space === 'string' && SPACE.test(space)) out[name] = { base, space }
  }
  return out
}

/**
 * What a successful notelet call touched, or null. `note_get` counts only
 * with `to_file` (a read into a file to edit); a plain read is not a write.
 * `servers` are the MCP server names that count (default: the two usual ones).
 */
export function touched(
  tool: string,
  args: Record<string, unknown>,
  text: string | undefined,
  servers: readonly string[] = DEFAULT_SERVERS,
): Touched | null {
  const m = TOOL.exec(tool)
  if (!m || text === undefined || !servers.includes(m[1])) return null
  const server = m[1]
  const op = m[2] as Touched['op']
  if (op === 'get' && typeof args.to_file !== 'string') return null
  let out: unknown
  try {
    out = JSON.parse(text)
  } catch {
    return null
  }
  if (typeof out !== 'object' || out === null) return null
  const { path, version } = out as { path?: unknown; version?: unknown }
  if (typeof path !== 'string' || typeof version !== 'number') return null
  return { server, path, version, op }
}

/**
 * The /ui page of a note of the server `entry` describes, or null without an
 * entry (a server that is not configured never borrows another's base). With a
 * space the page is `<base>/ui/s/<space>/note/<path>`; without one it is the
 * old `<base>/ui/note/<path>`, which the server redirects to the page in the
 * space of the token.
 */
export function uiUrl(entry: Server | undefined, path: string): string | null {
  const b = entry?.base.trim().replace(/\/+$/, '') ?? ''
  if (entry === undefined || b === '') return null
  return entry.space === undefined ? `${b}/ui/note/${path}` : `${b}/ui/s/${entry.space}/note/${path}`
}

/** Newest first, one entry per server and path, at most KEPT. */
export function remember(list: readonly Touched[], t: Touched): readonly Touched[] {
  return [t, ...list.filter(n => !(n.server === t.server && n.path === t.path))].slice(0, KEPT)
}

function label(n: Touched): string {
  return n.op === 'delete' ? `${n.path} (deleted v${n.version})` : `${n.path}@v${n.version}`
}

export const register: Register = (on, options) => {
  const servers = parseServers(options.ui_servers)
  const recorded = [...new Set([...DEFAULT_SERVERS, ...Object.keys(servers)])]

  on('session.start', async ($, e, next) => {
    await $.command.register({
      name: 'notes',
      description: 'List the notelet notes this session wrote, with /ui links',
    })
    return next(e)
  })

  on('command.run', { command: 'notes' }, async $ => {
    const list = await read($, notes)
    if (list.length === 0) return { text: 'No notelet note written in this session yet.' }
    const expanded = await update($, isExpanded, v => !v)
    const lines = list.map(n => {
      const url = n.op === 'delete' ? null : uiUrl(servers[n.server], n.path)
      return url ? `- [${n.server}] ${label(n)}  ${url}` : `- [${n.server}] ${label(n)}`
    })
    const hint = Object.keys(servers).length === 0 ? '\n(set ui_servers in /config for links)' : ''
    const mode = expanded ? 'band: all' : `band: last ${FOLDED}`
    return { text: `notelet notes in this session (${mode}):\n${lines.join('\n')}${hint}` }
  })

  on('tool.call', async ($, e, next) => {
    const ran = await next(e)
    if (ran.deny === undefined && ran.isError !== true) {
      const t = touched(e.tool, e as Record<string, unknown>, ran.text, recorded)
      if (t) await update($, notes, list => remember(list, t))
    }
    return ran
  }).catch(($, e, next) => next(e)) // a failed record must not change the call's result

  on('ui.render', { component: 'AbovePrompt' }, async ($, e, next) => {
    const list = await read($, notes)
    if (e.props.hasSurvey || list.length === 0) return next(e)
    const expanded = await read($, isExpanded)
    const shown = expanded ? list : list.slice(0, FOLDED)
    const { Box, Text, Link } = $.ui.resolve(e)

    return (
      <Box flexDirection="column">
        {shown.map(n => {
          const url = n.op === 'delete' ? null : uiUrl(servers[n.server], n.path)
          return (
            <Box key={`${n.server}:${n.path}`}>
              <Text dimColor>{n.server} </Text>
              {url ? <Link href={url} label={label(n)} /> : <Text>{label(n)}</Text>}
            </Box>
          )
        })}
        {!expanded && list.length > FOLDED ? (
          <Text dimColor>+{list.length - FOLDED} more: /notes</Text>
        ) : null}
      </Box>
    )
  })
}
