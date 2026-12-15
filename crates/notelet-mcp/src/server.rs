//! [`NoteletMcp`]: the MCP server. The tools (listed in the generated
//! `notelet://guides/tools`), the guide resources and two transports.
//! Every tool is one [`NoteService`] call plus serialisation. `note_get`
//! reads the whole note, its end (`tail_lines`, `max_bytes`) or a range of
//! lines (`first_line`, `last_line`; refused, not rounded, when outside the
//! note); `note_list` of an empty first page also answers `nearby` (the
//! paths close to the prefix) when no filter hid notes under it.
//! Writes (`note_put`, `note_append`, `note_delete`) answer a
//! [`WriteOutcome`] (path, version, updated_at, size in bytes, sha256,
//! changed) so the caller can verify the round trip without re-reading.
//! Domain errors come back as a failed tool result carrying
//! `{ "kind": ..., "message": ... }` (and `current_version` /
//! `expected_version` on a conflict) so an agent can act on them without
//! parsing prose. A `kind: "Validation"` answer also carries `reason` (which
//! input was refused, named by [`crate::wire::reason_of`]) and `detail` (the
//! message without its `invalid ...: ` prefix). The body is the
//! [`crate::wire::ErrorBody`] DTO, which [`crate::remote`] reads back with
//! the same type, and the `kind` names are [`crate::wire::ErrorKind`]. An
//! `Internal` failure is logged at
//! `error` with its cause chain and a domain error at `debug`.
//!
//! # The space and the actor of a call
//!
//! A call reaches one space and writes as one actor, and both come from one
//! value, the [`Bound`] of the call ([`crate::auth`]). The server holds no
//! service of its own, only a [`Binding`]: [`crate::auth::require_bearer`]
//! resolves the request's token to its `Bound` and leaves it in the HTTP
//! request, rmcp hands the request parts to the tool through its extensions,
//! and **every** tool, reads and writes alike, asks the binding for the
//! `Bound` of *this* call (and records the actor as the `actor` field of its
//! span). So within one MCP session each call is resolved by its own
//! request's token. Over stdio and on a loopback `serve` without tokens the
//! binding is fixed at start-up: one space, and the configured actor
//! (`NOTELET_ACTOR`). A `serve` with tokens has no fixed value, and a call
//! that arrives without a resolved one is an error (`internal_error`), never
//! the space or the actor of some default.
//!
//! No tool takes a space argument, and none can name another space: which
//! space a call reaches is decided by the credential or the start-up
//! configuration only. A URL can name a space (`/mcp/s/<space>`), but only as
//! a check made before rmcp sees the request: it must be the space the
//! credential or the configuration already decided, or the request is refused
//! ([`crate::auth::require_bearer`], [`crate::auth::require_fixed_space`]).
//! The one tool that mentions the space is the read-only `space_current`,
//! which answers `{ "id": <n>, "name": "<name>" }` for the space of the call,
//! so that an agent knows where it is and a process that uses this notelet as
//! its store ([`crate::remote`]) learns which space its token reaches. A
//! write that reaches a space deleted while the process ran answers `kind:
//! "SpaceNotFound"`, which is not the `NotFound` of a missing note, so that
//! an agent does not create the note again.
//!
//! # What `tools/list` declares
//!
//! Every tool carries annotations, because the MCP defaults (not read-only,
//! destructive, not idempotent, open world) would announce even `note_get`
//! as a destructive tool that reaches the outside world. All tools set
//! `openWorldHint: false` (the store is closed). `note_list`, `note_search`,
//! `note_history`, `note_dump` and `note_get` are `readOnlyHint: true`;
//! `note_put`, `note_restore` and `note_delete` are `destructiveHint: true`
//! and `idempotentHint: true`; `note_append` is `destructiveHint: false` and
//! `idempotentHint: false`. In local mode `note_get` can write `to_file`, so
//! [`NoteletMcp::router_for`] replaces its annotations there by the
//! destructive, idempotent set.
//!
//! The input schemas carry what the tools accept: the fixed-value fields
//! (`note_put.on_conflict`, `note_restore.source`, the `field` and `op` of a
//! `note_list` filter) are enums, so the schema has `enum` and a value outside
//! it fails at parameter parsing, and each `limit` has `minimum` / `maximum`
//! (`1..=1000`; `note_dump` `1..=100`; `note_history` `1..=50`). A `limit`
//! outside the range that still reaches the service is refused with
//! `kind: "Validation"`; it is never clamped. A value outside an enum
//! (`on_conflict`, `source`, a filter `field` or `op`) never reaches a tool:
//! rmcp answers it as an invalid-params protocol error (-32602, "failed to
//! deserialize parameters: ..."), not as a tool result with `kind: "Validation"`.
//!
//! # Why a result is one JSON text block
//!
//! A tool answers a single text content block holding the JSON, with no
//! `outputSchema` and no `structuredContent`. `outputSchema` is optional in
//! the MCP specification (2026-07-28); every client reads text content,
//! several ignore `structuredContent`, and others drop the text when
//! `structuredContent` is present, so adding it would make some clients see
//! less than they see now. What a structured result means is also still being
//! revised upstream. Revisit when the specification settles on a client
//! returning one or the other (at that point declare `outputSchema` from the
//! result types and return both forms).
//!
//! # Local mode
//!
//! Local mode adds a file projection (see [`crate::files`] for the file
//! root, the writes and the conflict file): `note_get` takes `to_file`,
//! `note_put` takes `from_file` and `on_conflict`, and the tool
//! `note_restore` exists. It needs a file root, which is `NOTELET_FILE_ROOT`
//! and nothing else (no working-directory default), and it needs the caller
//! to be the operator's own process:
//!
//! * `stdio` is local when `NOTELET_FILE_ROOT` is set.
//! * `serve` is local only when the bind address is loopback, the root is
//!   set and at least one token is configured ([`local_root`]). A tokenless
//!   loopback port can be reached by any local process or browser page, so
//!   it never gets file access. When `serve` is not local it logs one line
//!   at startup giving the reason.
//!
//! The root should be outside any repository checkout, since note bodies are
//! private. In any other mode the file parameters and `note_restore` are
//! absent.
//!
//! The split is by **router**, not by parameter type. The parameter structs
//! hold every field, and [`NoteletMcp::router_for`] builds the router a
//! server instance lists and dispatches from: the local one is the full
//! `#[tool_router]` router with the local usage notes appended to two
//! descriptions; the public one drops `note_restore`, removes
//! [`LOCAL_ONLY_PARAMS`] from every input schema, and makes `body` of
//! `note_put` a required string (it is optional in the local schema, where
//! `from_file` can stand in for it). A client of a non-local server therefore
//! never sees a file parameter, and if it sends one anyway the call fails
//! with `kind: "Validation"` instead of the field being silently ignored.
//! `just gen-docs` renders the tool table from both routers; the "local
//! only" column is their difference.
//!
//! # Files and conflicts
//!
//! The file logic is in [`crate::files`]; this module routes and maps to
//! JSON. `note_get` with `to_file` writes the body to the file (overwriting
//! it, except a file holding an unresolved conflict) and answers the note
//! without `body`, plus its `sha256` and the `file`; it is refused with
//! `tail_lines`, `max_bytes`, `first_line` or `last_line`, since a partial
//! body written to a file would later replace the whole note. `note_put` takes exactly one of `body` and
//! `from_file`; a file that is not UTF-8 or has a notelet header line is
//! refused. The locking is unchanged: without `expected_version` a put
//! only creates. With `on_conflict: "mark"` (only with `from_file`, only in
//! local mode; the default is `"fail"`) a `Conflict` also rewrites the file
//! into ours / base / theirs, and `note_restore` turns it back into one of
//! them. The base revision is found by version in `note_history` (metadata
//! first, then the bodies up to the match).
//!
//! The errors added: `kind: "Validation"` for a refused input (also a name
//! outside the file root) and `kind: "File"` for a failed read or write, both
//! with `message`. A `Conflict` on a marking put carries, besides
//! `current_version` and `expected_version`, `marked` (`true` when the file
//! was rewritten, `false` when it was not, the message says why, e.g. the
//! file changed during the put), `file`, and `base_version` when the file
//! has a base section. `note_restore` answers `{ file, source,
//! expected_version, section_version }`.

use std::sync::Arc;

use notelet_core::service::{FilterInput, History};
use notelet_core::{
    CoreError, ListHint, Listing, NoteMeta, NoteService, PrefixHint, ReadRequest, Space, SpaceId,
    SpaceName, WriteOutcome,
};
use rmcp::handler::server::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{
    CallToolResult, ContentBlock, Extensions, ListResourcesResult, PaginatedRequestParams,
    ReadResourceRequestParams, ReadResourceResponse, ServerCapabilities, ServerConfig,
    ToolAnnotations,
};
use rmcp::service::RequestContext;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{tool, tool_handler, tool_router, ErrorData as McpError, RoleServer, ServerHandler};
use serde::{Deserialize, Serialize};

use crate::auth::{Access, Binding, Bound};
use crate::config::Config;
use crate::files::{self, FileError, FileRoot};
use crate::resources;
use crate::wire::{ErrorBody, ErrorKind};

/// The parameters that exist only in local mode. They are removed from the
/// tool schemas of every other mode.
pub(crate) const LOCAL_ONLY_PARAMS: &[&str] = &["to_file", "from_file", "on_conflict"];

/// The tool that exists only in local mode.
pub(crate) const LOCAL_ONLY_TOOL: &str = "note_restore";

/// Text appended to a tool's description in local mode only.
const LOCAL_NOTES: &[(&str, &str)] = &[
    (
        "note_get",
        "Local mode: to_file (a path relative to the file root, parent directories are created) writes the body to that file (overwriting it, unless it holds an unresolved conflict) and leaves body out of the answer, which still has version, size and sha256 (of the file); use it for a body too large to pass through your context. to_file is refused together with tail_lines, max_bytes, first_line or last_line, because a partial body in a file would later replace the whole note.",
    ),
    (
        "note_put",
        "Local mode: give exactly one of body and from_file (a path relative to the file root; UTF-8; refused while it still has notelet's conflict header lines). Locking is the same: without expected_version a put only creates. on_conflict (with from_file only) is \"fail\" (default) or \"mark\": on a Conflict, mark rewrites the file as ours (your file), base (the version you read, when expected_version was given and note_history still has it) and theirs (the current body), in git's marker form with line counts, and the error says marked=true; resolve the file, then note_restore it to a side or edit it by hand, and put again with expected_version=current_version (restoring ours and putting overwrites theirs, as git checkout --ours does). Unlike git, whole bodies are compared (no hunks), nothing is merged for you, and nothing is stored beyond the marker lines in the file.",
    ),
];

/// The server: how calls are bound to a space ([`Binding`]) and, in local
/// mode (see the module doc), the file root. It deliberately holds no
/// [`NoteService`] and no actor: a handler can only use the [`Bound`] it gets
/// from [`NoteletMcp::bound`] for its own call, so choosing a space cannot be
/// forgotten.
#[derive(Clone)]
pub struct NoteletMcp {
    binding: Binding,
    files: Option<Arc<FileRoot>>,
    routes: ToolRouter<Self>,
}

/// What `space_current` answers, and what [`crate::remote`] reads: a space as
/// JSON. The domain types carry no serde (see `notelet_core`), so the wire
/// shape is this DTO, mapped at the boundary.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct SpaceAnswer {
    pub id: i64,
    pub name: String,
}

impl From<&Space> for SpaceAnswer {
    fn from(space: &Space) -> Self {
        Self {
            id: space.id.get(),
            name: space.name.to_string(),
        }
    }
}

impl SpaceAnswer {
    /// Back to a [`Space`]; the name is checked again, because it comes from
    /// another process.
    pub(crate) fn into_space(self) -> Result<Space, CoreError> {
        Ok(Space {
            id: SpaceId::new(self.id),
            name: SpaceName::parse(&self.name)?,
        })
    }
}

// ---------------------------------------------------------------------------
// tool inputs
// ---------------------------------------------------------------------------

/// `note_get` input.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct GetParams {
    /// Note path, e.g. `projects/x/journal.md`.
    pub path: String,
    /// Return only the last N lines (at least 1). A single trailing newline is not counted.
    #[schemars(range(min = 1))]
    pub tail_lines: Option<u32>,
    /// Return at most this many bytes of the end (at least 1), starting on a line when possible.
    #[schemars(range(min = 1))]
    pub max_bytes: Option<u32>,
    /// Return only the lines from this one on (1-based, at least 1), the same line numbers as a `#L<first>-L<last>` reference. Without `last_line`, to the end of the note.
    #[schemars(range(min = 1))]
    pub first_line: Option<u32>,
    /// Return only the lines up to this one, inclusive (1-based, at least 1). Without `first_line`, from line 1.
    #[schemars(range(min = 1))]
    pub last_line: Option<u32>,
    /// Local mode only. Write the body to this file (relative to the file
    /// root) instead of returning it.
    pub to_file: Option<String>,
}

/// `note_put` input.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct PutParams {
    /// Note path.
    pub path: String,
    /// The whole new body (Markdown).
    pub body: Option<String>,
    /// Local mode only. Read the whole new body from this file (relative to
    /// the file root) instead of `body`.
    pub from_file: Option<String>,
    /// The version you last read. Omit to create a note that must not exist yet.
    pub expected_version: Option<i64>,
    /// Local mode only, with `from_file`: `"fail"` (default) or `"mark"`.
    pub on_conflict: Option<OnConflict>,
}

/// What `note_put` does with a file on a `Conflict` (`on_conflict`). The
/// variants carry `//` comments, not doc comments: a doc comment makes
/// schemars emit `oneOf`/`const` instead of the plain `enum` clients expect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum OnConflict {
    // Only report the conflict (the default).
    Fail,
    // Also rewrite the file into ours / base / theirs.
    Mark,
}

/// The section `note_restore` writes back (`source`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum RestoreSource {
    // Your file, as it was before marking.
    Ours,
    // The note's body at the time of the conflict.
    Theirs,
    // The version you had read.
    Base,
}

impl RestoreSource {
    fn as_str(self) -> &'static str {
        match self {
            Self::Ours => "ours",
            Self::Theirs => "theirs",
            Self::Base => "base",
        }
    }
}

/// `note_restore` input (local mode only).
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct RestoreParams {
    /// A conflict file written by `note_put` with `on_conflict: "mark"`,
    /// relative to the file root.
    pub file: String,
    /// Which section to restore: `"ours"`, `"theirs"` or `"base"`.
    pub source: RestoreSource,
}

/// `note_delete` input.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DeleteParams {
    /// Note path.
    pub path: String,
    /// The version you last read. Required: the delete is refused if someone
    /// wrote in between. (Declared optional only so that a call without it is
    /// answered as `Validation` instead of a schema error.)
    pub expected_version: Option<i64>,
}

/// `note_append` input.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct AppendParams {
    /// Note path; created if missing.
    pub path: String,
    /// Text to add at the end. A trailing newline is ensured.
    pub text: String,
}

/// One predicate of `note_list`.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct FilterParam {
    /// `path` | `updated_at` | `updated_by`
    pub field: FilterField,
    /// `eq` | `ne` | `like` | `ilike` | `gt` | `lt` | `gte` | `lte`
    pub op: FilterOp,
    /// Compared as text; as RFC 3339 for `updated_at`; as a LIKE pattern for `like` / `ilike`.
    pub value: String,
}

/// The fields `note_list` can filter on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FilterField {
    Path,
    UpdatedAt,
    UpdatedBy,
}

impl FilterField {
    fn as_str(self) -> &'static str {
        match self {
            Self::Path => "path",
            Self::UpdatedAt => "updated_at",
            Self::UpdatedBy => "updated_by",
        }
    }
}

/// The comparison operators of a `note_list` filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum FilterOp {
    Eq,
    Ne,
    Like,
    Ilike,
    Gt,
    Lt,
    Gte,
    Lte,
}

impl FilterOp {
    fn as_str(self) -> &'static str {
        match self {
            Self::Eq => "eq",
            Self::Ne => "ne",
            Self::Like => "like",
            Self::Ilike => "ilike",
            Self::Gt => "gt",
            Self::Lt => "lt",
            Self::Gte => "gte",
            Self::Lte => "lte",
        }
    }
}

/// `note_list` input.
#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct ListParams {
    /// Only paths starting with this (e.g. `projects/x/`). Empty = all.
    pub prefix: Option<String>,
    /// Predicates, ANDed.
    pub filters: Option<Vec<FilterParam>>,
    /// Page size, 1..=1000 (default 100); outside the range is refused.
    #[schemars(range(min = 1, max = 1000))]
    pub limit: Option<u32>,
    /// `next_cursor` from the previous page (exclusive: the page starts
    /// strictly after that path).
    pub cursor: Option<String>,
}

/// `note_search` input.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct SearchParams {
    /// Case-insensitive substring to find in paths and bodies. `%` and `_` are literal.
    pub text: String,
    /// Only paths starting with this.
    pub prefix: Option<String>,
    /// Page size, 1..=1000 (default 100); outside the range is refused.
    #[schemars(range(min = 1, max = 1000))]
    pub limit: Option<u32>,
    /// `next_cursor` from the previous page (exclusive: the page starts
    /// strictly after that path).
    pub cursor: Option<String>,
}

/// `note_history` input.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct HistoryParams {
    /// Note path.
    pub path: String,
    /// How many replaced or deleted bodies, newest first, 1..=50 (default 20); outside the range is refused.
    #[schemars(range(min = 1, max = 50))]
    pub limit: Option<u32>,
    /// Include each revision's body (default true). `false` returns only
    /// path, version, updated_at, updated_by and size (bytes, UTF-8).
    pub include_body: Option<bool>,
}

/// `note_dump` input.
#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct DumpParams {
    /// Only paths starting with this. Empty = everything.
    pub prefix: Option<String>,
    /// Page size, 1..=100 (default 20): every item carries a body; outside the range is refused.
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
    /// `next_cursor` from the previous page (exclusive: the page starts
    /// strictly after that path).
    pub cursor: Option<String>,
}

// ---------------------------------------------------------------------------
// result helpers
// ---------------------------------------------------------------------------

fn ok_json<S: serde::Serialize>(value: &S) -> Result<CallToolResult, McpError> {
    Ok(CallToolResult::success(vec![ContentBlock::json(value)?]))
}

/// What `note_list` answers: `{ items, next_cursor }` as before, plus
/// `nearby` only when the listing was empty and looked at its neighbours
/// ([`PrefixHint::Nearby`], even when the list is empty: "looked, nothing is
/// near"). `NotLooked` and `PrefixHasNotes` add nothing: a filter that removed
/// every note under the prefix is not a mistyped prefix. This DTO is where the
/// hint becomes wire; the domain types carry no serde.
#[derive(Debug, Serialize)]
struct ListAnswer<'a> {
    items: &'a [NoteMeta],
    next_cursor: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    nearby: Option<&'a [String]>,
}

impl<'a> ListAnswer<'a> {
    fn of(listing: &'a Listing) -> Self {
        let page = listing.page();
        Self {
            items: &page.items,
            next_cursor: page.next_cursor.as_deref(),
            nearby: match listing.hint() {
                PrefixHint::Nearby(v) => Some(v.as_slice()),
                PrefixHint::NotLooked | PrefixHint::PrefixHasNotes => None,
            },
        }
    }
}

fn write_json(r: Result<WriteOutcome, CoreError>) -> Result<CallToolResult, McpError> {
    match r {
        Ok(w) => ok_json(&w),
        Err(e) => Ok(core_error(e)),
    }
}

/// A failed tool result: the [`ErrorBody`] as its one text block.
fn error_result(body: &ErrorBody) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(body.to_text())])
}

/// A refused or failed file operation as a failed tool result.
fn file_error(err: &FileError) -> CallToolResult {
    let kind = err.kind();
    tracing::debug!(kind = kind.as_str(), error = %err, "tool rejected");
    error_result(&ErrorBody::new(kind, err.message().to_string()))
}

/// A request that breaks a rule of the tool itself.
fn refuse(message: impl Into<String>) -> CallToolResult {
    file_error(&FileError::Refused(message.into()))
}

/// A domain error as a failed tool result with a machine-readable body. A
/// conflict also carries `current_version` and `expected_version` (`null`
/// when the caller passed none, i.e. tried to create); a validation error
/// carries `reason` (which input was refused, named by [`crate::wire`]) and
/// `detail` (its message without the `invalid ...: ` prefix).
///
/// This is the one place a [`CoreError`] becomes a `kind`. Whether it is
/// `Validation` is the core's answer ([`CoreError::validation_kind`]); the
/// rest is decided here. The space errors keep their own meaning:
/// `SpaceNotFound` is a kind of its own and not `NotFound` (an agent that read
/// "not found" for a note would create it again, and a write into a space that
/// is gone fails the same way every time), `SpaceExists` is a `Conflict` on
/// the name, `InvalidSpaceName` is `Validation`.
fn core_error(err: CoreError) -> CallToolResult {
    let validation = err.validation_kind();
    let kind = if validation.is_some() {
        ErrorKind::Validation
    } else {
        match &err {
            CoreError::NotFound(_) => ErrorKind::NotFound,
            CoreError::SpaceNotFound(_) => ErrorKind::SpaceNotFound,
            CoreError::VersionConflict { .. } | CoreError::SpaceExists(_) => ErrorKind::Conflict,
            _ => ErrorKind::Internal,
        }
    };
    if kind == ErrorKind::Internal {
        tracing::error!(kind = kind.as_str(), error = %err.chain(), "tool failed");
    } else {
        tracing::debug!(kind = kind.as_str(), error = %err, "tool rejected");
    }
    let mut body = ErrorBody::new(kind, err.chain().to_string());
    if let (Some(validation), Some(detail)) = (validation, err.detail()) {
        body = body.validation(validation, detail);
    }
    if let CoreError::VersionConflict {
        expected, current, ..
    } = &err
    {
        body = body.conflict(*expected, *current);
    }
    error_result(&body)
}

fn filters(input: Option<Vec<FilterParam>>) -> Vec<FilterInput> {
    input
        .unwrap_or_default()
        .into_iter()
        .map(|f| FilterInput {
            field: f.field.as_str().into(),
            op: f.op.as_str().into(),
            value: f.value,
        })
        .collect()
}

/// Apply `f` to the `properties` of a tool's input schema.
fn edit_properties(
    tool: &mut rmcp::model::Tool,
    f: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>),
) {
    let schema = Arc::make_mut(&mut tool.input_schema);
    if let Some(props) = schema
        .get_mut("properties")
        .and_then(serde_json::Value::as_object_mut)
    {
        f(props);
    }
}

/// The refusal for a local-only parameter (or the tool) outside local mode.
fn not_local(what: &str) -> CallToolResult {
    refuse(format!(
        "{what} is available only in local mode: NOTELET_FILE_ROOT must be set to an existing \
         directory and, for serve, the bind address must be loopback and a token configured"
    ))
}

// ---------------------------------------------------------------------------
// tools
// ---------------------------------------------------------------------------

#[tool_router]
impl NoteletMcp {
    /// Build the server over a binding, not in local mode: no file
    /// parameters, no `note_restore`.
    pub fn new(binding: Binding) -> Self {
        Self {
            binding,
            files: None,
            routes: Self::router_for(false),
        }
    }

    /// Build the server in local mode, with file names relative to `root`.
    pub fn local(binding: Binding, root: FileRoot) -> Self {
        Self {
            binding,
            files: Some(Arc::new(root)),
            routes: Self::router_for(true),
        }
    }

    /// The tool router of one mode (see the module doc).
    pub(crate) fn router_for(local: bool) -> ToolRouter<Self> {
        let mut router = Self::tool_router();
        if local {
            for (name, note) in LOCAL_NOTES {
                if let Some(route) = router.map.get_mut(*name) {
                    let d = route.attr.description.take().unwrap_or_default();
                    route.attr.description = Some(format!("{d} {note}").into());
                }
            }
            // `to_file` makes `note_get` a writer (of a local file).
            if let Some(route) = router.map.get_mut("note_get") {
                route.attr.annotations = Some(
                    ToolAnnotations::new()
                        .read_only(false)
                        .destructive(true)
                        .idempotent(true)
                        .open_world(false),
                );
            }
            if let Some(route) = router.map.get_mut("note_put") {
                edit_properties(&mut route.attr, |props| {
                    if let Some(serde_json::Value::String(d)) =
                        props.get_mut("body").and_then(|b| b.get_mut("description"))
                    {
                        d.push_str(" Give exactly one of body and from_file.");
                    }
                });
            }
        } else {
            router.remove_route(LOCAL_ONLY_TOOL);
            for route in router.map.values_mut() {
                edit_properties(&mut route.attr, |props| {
                    for name in LOCAL_ONLY_PARAMS {
                        props.remove(*name);
                    }
                });
                // the enum of a removed parameter must not stay behind in $defs
                let schema = Arc::make_mut(&mut route.attr.input_schema);
                if let Some(defs) = schema
                    .get_mut("$defs")
                    .and_then(serde_json::Value::as_object_mut)
                {
                    defs.remove("OnConflict");
                    if defs.is_empty() {
                        schema.remove("$defs");
                    }
                }
            }
            if let Some(route) = router.map.get_mut("note_put") {
                let schema = Arc::make_mut(&mut route.attr.input_schema);
                if let Some(req) = schema
                    .get_mut("required")
                    .and_then(serde_json::Value::as_array_mut)
                {
                    req.push("body".into());
                }
                edit_properties(&mut route.attr, |props| {
                    if let Some(body) = props.get_mut("body").and_then(|b| b.as_object_mut()) {
                        body.insert("type".into(), "string".into());
                    }
                });
            }
        }
        router
    }

    /// The space, actor and service of this call, and nothing else: the one
    /// [`Bound`] the binding gives for it. For a `serve` with tokens it is the
    /// value [`crate::auth::require_bearer`] resolved from this request's
    /// token and put in the HTTP request (rmcp keeps the request parts in the
    /// extensions); for a fixed binding it is the one made at start-up. A call
    /// with no resolved value is refused as a server error, not given a
    /// default. The actor is recorded on the current span.
    fn bound(&self, ext: &Extensions) -> Result<Bound, McpError> {
        let requested = ext
            .get::<axum::http::request::Parts>()
            .map(|parts| &parts.extensions);
        let bound = self.binding.resolve(requested).map_err(|e| {
            tracing::error!(error = %e, "tool call without a resolved space");
            McpError::internal_error(e.to_string(), None)
        })?;
        tracing::Span::current().record("actor", bound.actor().as_str());
        Ok(bound)
    }

    #[tool(
        annotations(read_only_hint = true, open_world_hint = false),
        description = "The space this connection is in, as {id, name}. No arguments. Every note, list, search, dump and history you get is of this space only, and no tool takes a space: the space is decided by the credential (or the server's start-up configuration), never by a call. A write that finds this space gone answers kind=SpaceNotFound, which is not a missing note."
    )]
    #[tracing::instrument(level = "debug", skip_all, fields(tool = "space_current", actor = tracing::field::Empty))]
    async fn space_current(&self, ext: Extensions) -> Result<CallToolResult, McpError> {
        let bound = self.bound(&ext)?;
        match bound.space().get().await {
            Ok(space) => ok_json(&SpaceAnswer::from(&space)),
            Err(e) => Ok(core_error(e)),
        }
    }

    #[tool(
        annotations(read_only_hint = true, open_world_hint = false),
        description = "Read one note: path, body (Markdown), version, updated_at, updated_by, size, truncated. Optional tail_lines (>= 1) returns only the last N lines and max_bytes (>= 1) caps the bytes returned, cut on a line start where possible; use them to read the end of a long journal. Optional first_line and last_line (1-based, inclusive, either may be left out) return only those lines, numbered as in a browser-view reference #L<first>-L<last>; a range outside the note, a 0, first_line after last_line, or a combination with tail_lines or max_bytes is refused (kind=Validation, reason=lines) and the message says how many lines the note has. size is the whole body in bytes (as note_list reports it) and truncated=true means body is only a part of the note (the end, or the lines you asked for). Keep the version if you intend to note_put, but NEVER note_put a body returned with truncated=true: it would replace the whole note with the fragment (to add to a journal use note_append)."
    )]
    #[tracing::instrument(level = "debug", skip_all, fields(tool = "note_get", path = %p.path, actor = tracing::field::Empty))]
    async fn note_get(
        &self,
        Parameters(p): Parameters<GetParams>,
        ext: Extensions,
    ) -> Result<CallToolResult, McpError> {
        let bound = self.bound(&ext)?;
        let svc = bound.notes();
        let req = ReadRequest {
            tail_lines: p.tail_lines,
            max_bytes: p.max_bytes,
            first_line: p.first_line,
            last_line: p.last_line,
        };
        let Some(file) = p.to_file.as_deref() else {
            return match svc.read(&p.path, &req).await {
                Ok(n) => ok_json(&n),
                Err(e) => Ok(core_error(e)),
            };
        };
        let Some(root) = self.files.as_deref() else {
            return Ok(not_local("to_file"));
        };
        if req != ReadRequest::default() {
            return Ok(refuse(
                "to_file cannot be combined with tail_lines, max_bytes, first_line or \
                 last_line: a partial body written to a file would later replace the whole \
                 note through note_put",
            ));
        }
        if let Err(e) = root.resolve(file) {
            return Ok(file_error(&e));
        }
        let note = match svc.get(&p.path).await {
            Ok(n) => n,
            Err(e) => return Ok(core_error(e)),
        };
        if let Err(e) = root.write_body(file, &note.body) {
            return Ok(file_error(&e));
        }
        let out = serde_json::json!({
            "path": note.path,
            "version": note.version,
            "updated_at": note.updated_at,
            "updated_by": note.updated_by,
            "size": note.body.len(),
            "truncated": false,
            "sha256": notelet_core::domain::sha256_hex(&note.body),
            "file": file,
        });
        ok_json(&out)
    }

    #[tool(
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = true,
            open_world_hint = false
        ),
        description = "Create or replace a note's whole body with optimistic locking. Omit expected_version to create (fails with kind=Conflict if it exists); pass the version you read to replace (fails with kind=Conflict and current_version if someone wrote in between — re-read, merge, retry). The replaced body is kept in history. A body identical to the current one changes nothing (changed=false). Returns path, version, updated_at, size (bytes, UTF-8), sha256, changed."
    )]
    #[tracing::instrument(level = "debug", skip_all, fields(tool = "note_put", path = %p.path, actor = tracing::field::Empty))]
    async fn note_put(
        &self,
        Parameters(p): Parameters<PutParams>,
        ext: Extensions,
    ) -> Result<CallToolResult, McpError> {
        let bound = self.bound(&ext)?;
        let (svc, actor) = (bound.notes(), bound.actor().as_str());
        let mark = p.on_conflict == Some(OnConflict::Mark);
        let root = self.files.as_deref();
        if root.is_none() {
            for (given, name) in [
                (p.from_file.is_some(), "from_file"),
                (p.on_conflict.is_some(), "on_conflict"),
            ] {
                if given {
                    return Ok(not_local(name));
                }
            }
        }
        if p.on_conflict.is_some() && p.from_file.is_none() {
            return Ok(refuse("on_conflict needs from_file"));
        }
        let body = match (p.body.as_deref(), p.from_file.as_deref(), root) {
            (Some(_), Some(_), _) => {
                return Ok(refuse("give exactly one of body and from_file, not both"));
            }
            (None, None, None) => return Ok(refuse("body is required")),
            (None, None, Some(_)) => {
                return Ok(refuse(
                    "give exactly one of body and from_file, got neither",
                ));
            }
            (Some(b), None, _) => b.to_string(),
            (None, Some(f), Some(root)) => match root.read_body(f) {
                Ok(text) => text,
                Err(e) => return Ok(file_error(&e)),
            },
            (None, Some(_), None) => unreachable!("refused above"),
        };
        match svc.put(&p.path, &body, p.expected_version, actor).await {
            Err(CoreError::VersionConflict {
                expected, current, ..
            }) if mark => {
                let file = p.from_file.as_deref().unwrap_or_default();
                let root = root.expect("mark implies from_file implies local");
                Ok(Self::mark_conflict(svc, root, file, &p.path, &body, expected, current).await)
            }
            other => write_json(other),
        }
    }

    #[tool(
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = true,
            open_world_hint = false
        ),
        description = "Rewrite a conflict file (written by note_put with on_conflict=\"mark\") to one section's body, exactly as it was before marking; local mode only. Pass source as \"ours\" (your file), \"theirs\" (the note's body at the time of the conflict) or \"base\" (the version you had read). Answers file, source, expected_version (the theirs version: pass it to the next note_put) and section_version (the version the restored body belongs to: theirs or base; null for ours). Restoring ours and putting overwrites theirs, as git checkout --ours does; restoring theirs and editing keeps their work. A file that is not a well-formed conflict file, whose line counts do not match, or that has no such section, is an error and stays unchanged. Unlike git there is no merge and no stored state: the markers in the file are all there is."
    )]
    #[tracing::instrument(level = "debug", skip_all, fields(tool = "note_restore", file = %p.file))]
    async fn note_restore(
        &self,
        Parameters(p): Parameters<RestoreParams>,
    ) -> Result<CallToolResult, McpError> {
        let Some(root) = self.files.as_deref() else {
            return Ok(not_local(LOCAL_ONLY_TOOL));
        };
        match files::restore(root, &p.file, p.source.as_str()) {
            Ok(r) => ok_json(&serde_json::json!({
                "file": p.file,
                "source": p.source.as_str(),
                "expected_version": r.expected_version,
                "section_version": r.section_version,
            })),
            Err(e) => Ok(file_error(&e)),
        }
    }

    #[tool(
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        ),
        description = "Append text to the end of a note (created if missing), on its own line. No version needed: an append cannot overwrite anyone. Use this for journals; it is also the way to upload a large body in chunks: the first append creates the note. Returns path, version, updated_at, size (bytes, UTF-8), sha256, changed."
    )]
    #[tracing::instrument(level = "debug", skip_all, fields(tool = "note_append", path = %p.path, actor = tracing::field::Empty))]
    async fn note_append(
        &self,
        Parameters(p): Parameters<AppendParams>,
        ext: Extensions,
    ) -> Result<CallToolResult, McpError> {
        let bound = self.bound(&ext)?;
        write_json(
            bound
                .notes()
                .append(&p.path, &p.text, bound.actor().as_str())
                .await,
        )
    }

    #[tool(
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = true,
            open_world_hint = false
        ),
        description = "Remove a note. Its body stays readable through note_history as the last revision. Requires expected_version (the version you read; refused with Conflict if someone wrote in between). Answers the removed note's version, size and sha256."
    )]
    #[tracing::instrument(level = "debug", skip_all, fields(tool = "note_delete", path = %p.path, actor = tracing::field::Empty))]
    async fn note_delete(
        &self,
        Parameters(p): Parameters<DeleteParams>,
        ext: Extensions,
    ) -> Result<CallToolResult, McpError> {
        let bound = self.bound(&ext)?;
        let Some(expected) = p.expected_version else {
            return Ok(refuse(
                "note_delete needs expected_version: the version you last read (note_get)",
            ));
        };
        write_json(
            bound
                .notes()
                .delete(&p.path, expected, bound.actor().as_str())
                .await,
        )
    }

    #[tool(
        annotations(read_only_hint = true, open_world_hint = false),
        description = "List notes (path, version, updated_at, updated_by, size in bytes (UTF-8); no body) under a prefix, filtered by ANDed predicates {field, op, value}. Fields: path, updated_at, updated_by. Ops: eq ne like ilike gt lt gte lte. Ordered by path; pass next_cursor as cursor to page (exclusive: the page starts strictly after that path). Default 100, max 1000; a limit outside 1..=1000 is refused (kind=Validation), not clamped. When the first page is empty, nearby (only then, and only when no filter hid notes under the prefix) lists up to 5 existing paths or directories close to the prefix, e.g. foo-proto/ for foo/; nearby=[] means none is close; an empty list without nearby is not a statement that nothing exists. See notelet://guides/filters."
    )]
    #[tracing::instrument(level = "debug", skip_all, fields(tool = "note_list", prefix = ?p.prefix, actor = tracing::field::Empty))]
    async fn note_list(
        &self,
        Parameters(p): Parameters<ListParams>,
        ext: Extensions,
    ) -> Result<CallToolResult, McpError> {
        let bound = self.bound(&ext)?;
        match bound
            .notes()
            .list(
                p.prefix.as_deref(),
                &filters(p.filters),
                p.limit,
                p.cursor,
                ListHint::Want,
            )
            .await
        {
            Ok(listing) => ok_json(&ListAnswer::of(&listing)),
            Err(e) => Ok(core_error(e)),
        }
    }

    #[tool(
        annotations(read_only_hint = true, open_world_hint = false),
        description = "Find notes whose path or body contains the text (case-insensitive substring, no wildcards) under a prefix. Returns path, a snippet around the first hit in the body (the start of the body when only the path matches), updated_at. Ordered by path; paged by next_cursor (exclusive: the page starts strictly after that path). Default limit 100, max 1000; a limit outside the range is refused (kind=Validation)."
    )]
    #[tracing::instrument(level = "debug", skip_all, fields(tool = "note_search", prefix = ?p.prefix, actor = tracing::field::Empty))]
    async fn note_search(
        &self,
        Parameters(p): Parameters<SearchParams>,
        ext: Extensions,
    ) -> Result<CallToolResult, McpError> {
        let bound = self.bound(&ext)?;
        match bound
            .notes()
            .search(&p.text, p.prefix.as_deref(), p.limit, p.cursor)
            .await
        {
            Ok(page) => ok_json(&page),
            Err(e) => Ok(core_error(e)),
        }
    }

    #[tool(
        annotations(read_only_hint = true, open_world_hint = false),
        description = "Bodies that note_put replaced or note_delete removed for this path, newest first (default 20, max 50; a limit outside 1..=50 is refused with kind=Validation). Appends do not create history. include_body=false returns only path, version, updated_at, updated_by, size (bytes, UTF-8)."
    )]
    #[tracing::instrument(level = "debug", skip_all, fields(tool = "note_history", path = %p.path, actor = tracing::field::Empty))]
    async fn note_history(
        &self,
        Parameters(p): Parameters<HistoryParams>,
        ext: Extensions,
    ) -> Result<CallToolResult, McpError> {
        let bound = self.bound(&ext)?;
        match bound
            .notes()
            .history(&p.path, p.limit, p.include_body.unwrap_or(true))
            .await
        {
            Ok(History::Full(revs)) => ok_json(&revs),
            Ok(History::Meta(revs)) => ok_json(&revs),
            Err(e) => Ok(core_error(e)),
        }
    }

    #[tool(
        annotations(read_only_hint = true, open_world_hint = false),
        description = "Paths and full bodies under a prefix, ordered by path and paged: default 20, max 100 (bodies are heavy; a limit outside 1..=100 is refused with kind=Validation); pass next_cursor as cursor (exclusive). For backups, exports, or leaving notelet: the result is a file tree."
    )]
    #[tracing::instrument(level = "debug", skip_all, fields(tool = "note_dump", prefix = ?p.prefix, actor = tracing::field::Empty))]
    async fn note_dump(
        &self,
        Parameters(p): Parameters<DumpParams>,
        ext: Extensions,
    ) -> Result<CallToolResult, McpError> {
        let bound = self.bound(&ext)?;
        match bound
            .notes()
            .dump(p.prefix.as_deref(), p.limit, p.cursor)
            .await
        {
            Ok(page) => ok_json(&page),
            Err(e) => Ok(core_error(e)),
        }
    }

    /// A put with `on_conflict: "mark"` lost the lock: read the current
    /// note (and the base revision, when `expected` names one that history
    /// still has), rewrite `file` as the conflict file, and answer the
    /// `Conflict` with `marked`, `file` and `base_version`. When marking is
    /// not possible the answer is the plain conflict with `marked: false`
    /// and the reason in the message.
    async fn mark_conflict(
        svc: &NoteService,
        root: &FileRoot,
        file: &str,
        path: &str,
        ours: &str,
        expected: Option<i64>,
        current: i64,
    ) -> CallToolResult {
        let conflict = CoreError::VersionConflict {
            path: path.to_string(),
            expected,
            current,
        };
        let unmarked = |current: i64, why: &str| {
            tracing::debug!(why, "conflict not marked");
            error_result(
                &ErrorBody::new(
                    ErrorKind::Conflict,
                    format!("{}; not marked: {why}", conflict.chain()),
                )
                .conflict(expected, current)
                .mark(false, file, None),
            )
        };
        let theirs = match svc.get(path).await {
            Ok(n) => n,
            Err(e) => return unmarked(current, &format!("the note could not be read back ({e})")),
        };
        let base = match expected {
            Some(v) => Self::base_of(svc, path, v).await,
            None => None,
        };
        let theirs_version = theirs.version;
        match files::mark(root, file, ours, base, (theirs_version, theirs.body)) {
            Err(why) => unmarked(theirs_version, &why),
            Ok(base_version) => error_result(
                &ErrorBody::new(
                    ErrorKind::Conflict,
                    format!(
                        "{}; {file:?} now holds ours, {}theirs (v{theirs_version}): resolve it (edit it, or note_restore it to a side; restoring ours overwrites theirs) and put again with expected_version={theirs_version}",
                        conflict.chain(),
                        if base_version.is_some() { "base, " } else { "" },
                    ),
                )
                .conflict(expected, theirs_version)
                .mark(true, file, base_version),
            ),
        }
    }

    /// The body of revision `version` of `path`, when history still has it.
    /// The metadata list finds the version (and only the version: a note
    /// deleted and created again continues its numbering, so a version names
    /// one body); then the bodies are read up to that revision.
    async fn base_of(svc: &NoteService, path: &str, version: i64) -> Option<(i64, String)> {
        let History::Meta(metas) = svc.history(path, Some(50), false).await.ok()? else {
            return None;
        };
        let at = metas.iter().position(|r| r.version == version)?;
        let History::Full(revs) = svc
            .history(path, Some(u32::try_from(at + 1).ok()?), true)
            .await
            .ok()?
        else {
            return None;
        };
        revs.into_iter()
            .find(|r| r.version == version)
            .map(|r| (version, r.body))
    }
}

#[tool_handler(router = self.routes)]
impl ServerHandler for NoteletMcp {
    fn get_info(&self) -> ServerConfig {
        let mut info = ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .build(),
        );
        info.server_info.name = "notelet".into();
        info.server_info.version = env!("CARGO_PKG_VERSION").into();
        info.instructions = Some(
            "notelet is a thin store of Markdown notes addressed by path \
             (projects/<repo>/journal.md, tasks/<task>/<file>.md, lists/<name>.md). \
             Read notelet://guides/onboarding first; notelet://guides/tools lists every tool."
                .into(),
        );
        info
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, McpError> {
        Ok(resources::list_all())
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, McpError> {
        resources::read(&request.uri)
            .map(Into::into)
            .ok_or_else(|| {
                McpError::resource_not_found(format!("unknown resource uri: {}", request.uri), None)
            })
    }
}

// ---------------------------------------------------------------------------
// transports
// ---------------------------------------------------------------------------

/// Serve over stdio for one local client, in the one space of `bound`. Local
/// mode (files under `root`) is on when a root is given.
pub async fn run_stdio(bound: Bound, root: Option<FileRoot>) -> anyhow::Result<()> {
    use rmcp::{transport::stdio, ServiceExt};
    let binding = Binding::Fixed(bound);
    let server = match root {
        Some(root) => NoteletMcp::local(binding, root),
        None => {
            tracing::info!("file projection off: NOTELET_FILE_ROOT is not set");
            NoteletMcp::new(binding)
        }
    };
    let service = server.serve(stdio()).await?;
    service.waiting().await?;
    Ok(())
}

/// The file root of a `serve` in local mode, or why there is none: local
/// mode needs a loopback bind, `NOTELET_FILE_ROOT`, and at least one token
/// (`authenticated`, see [`Access::is_authenticated`]).
pub(crate) fn local_root(cfg: &Config, authenticated: bool) -> Result<FileRoot, &'static str> {
    if !cfg.bind.ip().is_loopback() {
        return Err("the bind address is not loopback");
    }
    let Some(root) = &cfg.file_root else {
        return Err("NOTELET_FILE_ROOT is not set");
    };
    if !authenticated {
        return Err("no token is configured");
    }
    Ok(FileRoot::new(root.clone()))
}

/// Serve over streamable HTTP at `/mcp`, with `/healthz` open, a listed
/// bearer token required on `/mcp` when any token is configured (which also
/// decides the space and the actor of each call). The read-only browser view
/// ([`crate::ui`]) is merged in under `/ui`, behind HTTP Basic with the same
/// tokens. Local mode is decided by [`local_root`]; when it is off the reason
/// is logged once.
pub async fn run_http(access: Access, cfg: Config) -> anyhow::Result<()> {
    match local_root(&cfg, access.is_authenticated()) {
        Ok(_) => tracing::info!("file projection on"),
        Err(why) => tracing::info!("file projection off: {why}"),
    }
    let router = build_router(&access, &cfg);
    let listener = tokio::net::TcpListener::bind(cfg.bind).await?;
    tracing::info!(
        bind = %cfg.bind,
        auth = if access.is_authenticated() { "bearer" } else { "none (loopback)" },
        tokens = match &access {
            Access::Tokens { resolver, .. } => resolver.len(),
            Access::Open(_) => 0,
        },
        "serving notelet MCP at /mcp, read-only view at /ui/s/<space>/"
    );
    axum::serve(listener, router).await?;
    Ok(())
}

/// The full HTTP router `run_http` serves: `/healthz` (open), `/mcp`
/// (bearer when tokens are set; the token resolves to the space, actor and
/// service of the call) and `/ui` (Basic when tokens are set, loopback `Host`
/// only otherwise; every URL carries its space). Both doors are built from
/// the one [`Access`], so they agree on who may call and what they reach.
/// Split out so tests can drive it without binding a socket.
pub(crate) fn build_router(access: &Access, cfg: &Config) -> axum::Router {
    let root = local_root(cfg, access.is_authenticated()).ok();
    let ui = crate::ui::router(access.clone());
    let mut http_config = StreamableHttpServerConfig::default();
    http_config.json_response = true;
    if !cfg.bind.ip().is_loopback() {
        // bearer replaces the loopback-only Host check for hosted binds
        http_config.allowed_hosts.clear();
    }
    let binding = access.binding();
    let mcp = StreamableHttpService::new(
        move || {
            Ok(match &root {
                Some(root) => NoteletMcp::local(binding.clone(), root.clone()),
                None => NoteletMcp::new(binding.clone()),
            })
        },
        Arc::new(LocalSessionManager::default()),
        http_config,
    );

    // one service for `/mcp` and `/mcp/s/<space>`: rmcp does not look at the
    // path, so the middleware below is what makes the URL's space count
    let mcp_router = axum::Router::new().nest_service("/mcp", mcp);
    let mcp_router = match access {
        // `/mcp` takes the bearer token only: the view's cookie (`login`) is
        // not a credential here
        Access::Tokens { resolver, .. } => {
            let resolver = Arc::clone(resolver);
            mcp_router.layer(axum::middleware::from_fn(
                move |req: axum::extract::Request, next: axum::middleware::Next| {
                    let resolver = Arc::clone(&resolver);
                    async move { crate::auth::require_bearer(resolver, req, next).await }
                },
            ))
        }
        Access::Open(bound) => {
            let bound = bound.clone();
            mcp_router.layer(axum::middleware::from_fn(
                move |req: axum::extract::Request, next: axum::middleware::Next| {
                    let bound = bound.clone();
                    async move { crate::auth::require_fixed_space(bound, req, next).await }
                },
            ))
        }
    };
    axum::Router::new()
        .route("/healthz", axum::routing::get(|| async { "ok" }))
        .merge(mcp_router)
        .merge(ui)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::testing;
    use serde_json::json;

    /// A server fixed to one space `alpha`, writing as `test`, and the
    /// service of that space (to look at what the server stored).
    fn fixture() -> (NoteletMcp, NoteService) {
        let bound = testing::bound("alpha", "test");
        let svc = bound.notes().clone();
        (NoteletMcp::new(Binding::Fixed(bound)), svc)
    }

    fn server() -> NoteletMcp {
        fixture().0
    }

    #[test]
    fn storage_error_is_internal_and_carries_the_cause() {
        let r = core_error(CoreError::Storage(Box::new(std::io::Error::other(
            "db down",
        ))));
        let body: serde_json::Value = serde_json::from_str(&text_of(&r)).unwrap();
        assert_eq!(body["kind"], "Internal");
        assert!(body["message"].as_str().unwrap().contains("db down"));
    }

    fn tool(local: bool, name: &str) -> rmcp::model::Tool {
        NoteletMcp::router_for(local)
            .list_all()
            .into_iter()
            .find(|t| t.name == name)
            .unwrap_or_else(|| panic!("no tool {name}"))
    }

    /// `(read_only, destructive, idempotent, open_world)` of a tool.
    fn hints(local: bool, name: &str) -> [Option<bool>; 4] {
        let a = tool(local, name).annotations.expect("annotations");
        [
            a.read_only_hint,
            a.destructive_hint,
            a.idempotent_hint,
            a.open_world_hint,
        ]
    }

    #[test]
    fn tools_list_carries_annotations() {
        let (t, f) = (Some(true), Some(false));
        for local in [false, true] {
            for name in [
                "note_list",
                "note_search",
                "note_history",
                "note_dump",
                "space_current",
            ] {
                assert_eq!(hints(local, name), [t, None, None, f], "{name}");
            }
            for name in ["note_put", "note_delete"] {
                assert_eq!(hints(local, name), [f, t, t, f], "{name}");
            }
            assert_eq!(hints(local, "note_append"), [f, f, f, f]);
        }
        assert_eq!(hints(true, "note_restore"), [f, t, t, f]);
        // note_get reads on the public router and writes `to_file` on the local one
        assert_eq!(hints(false, "note_get"), [t, None, None, f]);
        assert_eq!(hints(true, "note_get"), [f, t, t, f]);
    }

    /// Every property name in a JSON schema, at any depth (`$defs` included).
    fn all_property_names(v: &serde_json::Value, out: &mut Vec<String>) {
        match v {
            serde_json::Value::Object(map) => {
                if let Some(serde_json::Value::Object(props)) = map.get("properties") {
                    out.extend(props.keys().cloned());
                }
                for child in map.values() {
                    all_property_names(child, out);
                }
            }
            serde_json::Value::Array(items) => {
                for child in items {
                    all_property_names(child, out);
                }
            }
            _ => {}
        }
    }

    /// Which space a call reaches is decided by the entry point, never by an
    /// argument: no tool, in either router, has an input property that names
    /// a space.
    #[test]
    fn no_tool_input_schema_names_a_space() {
        for local in [false, true] {
            let tools = NoteletMcp::router_for(local).list_all();
            assert!(tools.iter().any(|t| t.name == "space_current"));
            for t in tools {
                let mut names = Vec::new();
                all_property_names(
                    &serde_json::Value::Object((*t.input_schema).clone()),
                    &mut names,
                );
                for n in names {
                    assert!(
                        !n.to_ascii_lowercase().contains("space"),
                        "{} (local: {local}) takes {n}",
                        t.name
                    );
                }
            }
        }
        // and space_current itself takes nothing
        assert!(property_names(&tool(false, "space_current")).is_empty());
    }

    #[tokio::test]
    async fn space_current_answers_the_space_of_the_call() {
        let s = server();
        let r = s.space_current(Extensions::default()).await.unwrap();
        let answer = json_of(&r);
        // the exact answer, as an agent reads it
        eprintln!("space_current answers: {}", text_of(&r));
        assert_eq!(answer, serde_json::json!({"id": 1, "name": "alpha"}));
    }

    #[tokio::test]
    async fn space_errors_keep_their_own_kinds() {
        let kind = |e: CoreError| {
            let r = core_error(e);
            assert_eq!(r.is_error, Some(true));
            let v: serde_json::Value = serde_json::from_str(&text_of(&r)).unwrap();
            v["kind"].as_str().unwrap().to_string()
        };
        assert_eq!(kind(CoreError::NotFound("n/a.md".into())), "NotFound");
        // a space that is gone is not "a note is missing"
        assert_eq!(
            kind(CoreError::SpaceNotFound("alpha".into())),
            "SpaceNotFound"
        );
        assert_eq!(kind(CoreError::SpaceExists("alpha".into())), "Conflict");
        assert_eq!(
            kind(CoreError::InvalidSpaceName("Alpha".into())),
            "Validation"
        );
    }

    /// A write that reaches a space deleted under the running server answers
    /// `SpaceNotFound` through the tool, not `NotFound` and not `Internal`.
    #[tokio::test]
    async fn a_write_into_a_deleted_space_is_space_not_found() {
        use notelet_core::{MemorySpaces, SpaceService};
        let spaces = SpaceService::new(Arc::new(MemorySpaces::default()));
        let alpha = SpaceName::parse("alpha").unwrap();
        spaces.create(&alpha).await.unwrap();
        let bound = Bound::open(&spaces, &alpha, crate::auth::Actor::new("t"))
            .await
            .unwrap();
        let s = NoteletMcp::new(Binding::Fixed(bound));
        assert_ne!(
            put_note(&s, "n/a.md", "x", None).await.unwrap().is_error,
            Some(true)
        );

        spaces.delete(&alpha).await.unwrap();
        for r in [
            put_note(&s, "n/a.md", "y", Some(1)).await.unwrap(),
            put_note(&s, "n/b.md", "y", None).await.unwrap(),
            s.note_append(
                Parameters(AppendParams {
                    path: "n/b.md".into(),
                    text: "y".into(),
                }),
                Extensions::default(),
            )
            .await
            .unwrap(),
        ] {
            assert_eq!(r.is_error, Some(true));
            let v: serde_json::Value = serde_json::from_str(&text_of(&r)).unwrap();
            assert_eq!(v["kind"], "SpaceNotFound", "{v}");
        }
    }

    /// The schema of `$defs.<def>` or of the property itself.
    fn defs(t: &rmcp::model::Tool) -> serde_json::Value {
        t.input_schema
            .get("$defs")
            .cloned()
            .unwrap_or(serde_json::Value::Null)
    }

    #[test]
    fn tools_list_schemas_carry_enums_and_ranges() {
        let list = tool(false, "note_list");
        let d = defs(&list);
        assert_eq!(
            d["FilterField"]["enum"],
            serde_json::json!(["path", "updated_at", "updated_by"])
        );
        assert_eq!(
            d["FilterOp"]["enum"],
            serde_json::json!(["eq", "ne", "like", "ilike", "gt", "lt", "gte", "lte"])
        );
        assert_eq!(
            d["FilterParam"]["properties"]["field"]["$ref"],
            "#/$defs/FilterField"
        );
        let local_put = tool(true, "note_put");
        assert_eq!(
            defs(&local_put)["OnConflict"]["enum"],
            serde_json::json!(["fail", "mark"])
        );
        assert_eq!(
            defs(&tool(true, "note_restore"))["RestoreSource"]["enum"],
            serde_json::json!(["ours", "theirs", "base"])
        );
        // the public router has no on_conflict, so no enum for it either
        assert!(defs(&tool(false, "note_put")).get("OnConflict").is_none());

        for (name, max) in [
            ("note_list", 1000),
            ("note_search", 1000),
            ("note_history", 50),
            ("note_dump", 100),
        ] {
            let limit = &tool(false, name).input_schema["properties"]["limit"];
            assert_eq!(limit["minimum"], 1, "{name}");
            assert_eq!(limit["maximum"], max, "{name}");
        }
    }

    /// The schema enums and the core parsers name the same fields and ops.
    /// The exhaustive matches on the core types stop compiling when the core
    /// gains a variant, so the schema cannot silently fall behind.
    #[test]
    fn filter_enums_round_trip_through_the_core_parsers() {
        use notelet_core::{Field, Op};
        for v in [
            FilterField::Path,
            FilterField::UpdatedAt,
            FilterField::UpdatedBy,
        ] {
            let core = Field::parse(v.as_str()).unwrap();
            let back = match core {
                Field::Path => FilterField::Path,
                Field::UpdatedAt => FilterField::UpdatedAt,
                Field::UpdatedBy => FilterField::UpdatedBy,
            };
            assert_eq!(back, v);
            assert_eq!(core.column(), v.as_str());
        }
        for v in [
            FilterOp::Eq,
            FilterOp::Ne,
            FilterOp::Like,
            FilterOp::Ilike,
            FilterOp::Gt,
            FilterOp::Lt,
            FilterOp::Gte,
            FilterOp::Lte,
        ] {
            let back = match Op::parse(v.as_str()).unwrap() {
                Op::Eq => FilterOp::Eq,
                Op::Ne => FilterOp::Ne,
                Op::Like => FilterOp::Like,
                Op::ILike => FilterOp::Ilike,
                Op::Gt => FilterOp::Gt,
                Op::Lt => FilterOp::Lt,
                Op::Gte => FilterOp::Gte,
                Op::Lte => FilterOp::Lte,
            };
            assert_eq!(back, v);
        }
    }

    #[tokio::test]
    async fn out_of_range_limit_is_a_validation_error() {
        let s = server();
        let kind = |r: CallToolResult| {
            assert_eq!(r.is_error, Some(true));
            let v: serde_json::Value = serde_json::from_str(&text_of(&r)).unwrap();
            v["kind"].as_str().unwrap().to_string()
        };
        for limit in [0, 1001] {
            let r = s
                .note_list(
                    Parameters(ListParams {
                        limit: Some(limit),
                        ..Default::default()
                    }),
                    Extensions::default(),
                )
                .await
                .unwrap();
            assert_eq!(kind(r), "Validation", "list {limit}");
            let r = s
                .note_search(
                    Parameters(SearchParams {
                        text: "x".into(),
                        prefix: None,
                        limit: Some(limit),
                        cursor: None,
                    }),
                    Extensions::default(),
                )
                .await
                .unwrap();
            assert_eq!(kind(r), "Validation", "search {limit}");
        }
        for limit in [0, 101] {
            let r = s
                .note_dump(
                    Parameters(DumpParams {
                        limit: Some(limit),
                        ..Default::default()
                    }),
                    Extensions::default(),
                )
                .await
                .unwrap();
            assert_eq!(kind(r), "Validation", "dump {limit}");
        }
        for limit in [0, 51] {
            let r = s
                .note_history(
                    Parameters(HistoryParams {
                        path: "n/a.md".into(),
                        limit: Some(limit),
                        include_body: None,
                    }),
                    Extensions::default(),
                )
                .await
                .unwrap();
            assert_eq!(kind(r), "Validation", "history {limit}");
        }
        // the bounds themselves are accepted
        let r = s
            .note_list(
                Parameters(ListParams {
                    limit: Some(1000),
                    ..Default::default()
                }),
                Extensions::default(),
            )
            .await
            .unwrap();
        assert_ne!(r.is_error, Some(true));
    }

    fn text_of(r: &CallToolResult) -> String {
        r.content
            .iter()
            .filter_map(|c| c.as_text().map(|t| t.text.clone()))
            .collect::<Vec<_>>()
            .join("")
    }

    #[tokio::test]
    async fn put_conflict_is_a_machine_readable_error() {
        let s = server();
        let ok = s
            .note_put(
                Parameters(PutParams {
                    path: "projects/x/a.md".into(),
                    body: Some("one".into()),
                    from_file: None,
                    expected_version: None,
                    on_conflict: None,
                }),
                Extensions::default(),
            )
            .await
            .unwrap();
        assert_ne!(ok.is_error, Some(true));

        let conflict = s
            .note_put(
                Parameters(PutParams {
                    path: "projects/x/a.md".into(),
                    body: Some("two".into()),
                    from_file: None,
                    expected_version: Some(9),
                    on_conflict: None,
                }),
                Extensions::default(),
            )
            .await
            .unwrap();
        assert_eq!(conflict.is_error, Some(true));
        let body: serde_json::Value = serde_json::from_str(&text_of(&conflict)).unwrap();
        assert_eq!(body["kind"], "Conflict");
        assert_eq!(body["current_version"], 1);
        assert_eq!(body["expected_version"], 9);

        let create_again = put_note(&s, "projects/x/a.md", "two", None).await.unwrap();
        let body: serde_json::Value = serde_json::from_str(&text_of(&create_again)).unwrap();
        assert_eq!(body["kind"], "Conflict");
        assert!(body["expected_version"].is_null());
    }

    async fn put_note(
        s: &NoteletMcp,
        path: &str,
        body: &str,
        expected_version: Option<i64>,
    ) -> Result<CallToolResult, McpError> {
        s.note_put(
            Parameters(PutParams {
                path: path.into(),
                body: Some(body.into()),
                from_file: None,
                expected_version,
                on_conflict: None,
            }),
            Extensions::default(),
        )
        .await
    }

    fn json_of(r: &CallToolResult) -> serde_json::Value {
        assert_ne!(r.is_error, Some(true), "{}", text_of(r));
        let c = r.content.first().expect("content");
        match c.as_text() {
            Some(t) => serde_json::from_str(&t.text).unwrap(),
            None => serde_json::to_value(c).unwrap(),
        }
    }

    #[tokio::test]
    async fn put_reports_sha256_and_changed() {
        let s = server();
        let w = json_of(&put_note(&s, "n/a.md", "héllo", None).await.unwrap());
        assert_eq!(w["version"], 1);
        assert_eq!(w["changed"], true);
        assert_eq!(w["size"], 6);
        assert_eq!(
            w["sha256"],
            notelet_core::domain::sha256_hex("héllo").as_str()
        );
    }

    #[tokio::test]
    async fn put_same_body_reports_unchanged() {
        let s = server();
        put_note(&s, "n/a.md", "same", None).await.unwrap();
        let w = json_of(&put_note(&s, "n/a.md", "same", Some(1)).await.unwrap());
        assert_eq!(w["changed"], false);
        assert_eq!(w["version"], 1);
    }

    #[tokio::test]
    async fn delete_without_expected_version_is_validation() {
        let (s, svc) = fixture();
        put_note(&s, "n/d.md", "keep", None).await.unwrap();
        let r = s
            .note_delete(
                Parameters(DeleteParams {
                    path: "n/d.md".into(),
                    expected_version: None,
                }),
                Extensions::default(),
            )
            .await
            .unwrap();
        assert_eq!(r.is_error, Some(true));
        let body: serde_json::Value = serde_json::from_str(&text_of(&r)).unwrap();
        assert_eq!(body["kind"], "Validation");
        assert!(svc.get("n/d.md").await.is_ok());
    }

    #[tokio::test]
    async fn delete_then_get_is_not_found_and_history_keeps_it() {
        let s = server();
        put_note(&s, "n/d.md", "bye", None).await.unwrap();
        let w = json_of(
            &s.note_delete(
                Parameters(DeleteParams {
                    path: "n/d.md".into(),
                    expected_version: Some(1),
                }),
                Extensions::default(),
            )
            .await
            .unwrap(),
        );
        assert_eq!(w["version"], 1);
        let r = s
            .note_get(
                Parameters(GetParams {
                    path: "n/d.md".into(),
                    tail_lines: None,
                    max_bytes: None,
                    first_line: None,
                    last_line: None,
                    to_file: None,
                }),
                Extensions::default(),
            )
            .await
            .unwrap();
        assert_eq!(r.is_error, Some(true));
        let body: serde_json::Value = serde_json::from_str(&text_of(&r)).unwrap();
        assert_eq!(body["kind"], "NotFound");

        let h = json_of(
            &s.note_history(
                Parameters(HistoryParams {
                    path: "n/d.md".into(),
                    limit: None,
                    include_body: Some(false),
                }),
                Extensions::default(),
            )
            .await
            .unwrap(),
        );
        assert_eq!(h[0]["size"], 3);
        assert!(h[0].get("body").is_none());
    }

    /// `note_get` of `path` with no extensions (a fixed binding).
    async fn read(
        s: &NoteletMcp,
        path: &str,
        tail_lines: Option<u32>,
        max_bytes: Option<u32>,
    ) -> CallToolResult {
        s.note_get(
            Parameters(GetParams {
                path: path.into(),
                tail_lines,
                max_bytes,
                first_line: None,
                last_line: None,
                to_file: None,
            }),
            Extensions::default(),
        )
        .await
        .unwrap()
    }

    /// `note_get` of a line range.
    async fn read_lines(
        s: &NoteletMcp,
        path: &str,
        first_line: Option<u32>,
        last_line: Option<u32>,
    ) -> CallToolResult {
        s.note_get(
            Parameters(GetParams {
                path: path.into(),
                tail_lines: None,
                max_bytes: None,
                first_line,
                last_line,
                to_file: None,
            }),
            Extensions::default(),
        )
        .await
        .unwrap()
    }

    /// The JSON of a failed tool result.
    fn error_json(r: &CallToolResult) -> serde_json::Value {
        assert_eq!(r.is_error, Some(true), "{}", text_of(r));
        serde_json::from_str(&text_of(r)).unwrap()
    }

    #[tokio::test]
    async fn get_lines_through_the_tool() {
        let s = server();
        put_note(&s, "n/j.md", "l1\nl2\nl3\n", None).await.unwrap();

        let mid = json_of(&read_lines(&s, "n/j.md", Some(2), Some(2)).await);
        assert_eq!(mid["body"], "l2\n");
        assert_eq!(mid["size"], 9);
        assert_eq!(mid["truncated"], true);
        assert_eq!(mid["version"], 1);

        let from = json_of(&read_lines(&s, "n/j.md", Some(2), None).await);
        assert_eq!(from["body"], "l2\nl3\n");
        let upto = json_of(&read_lines(&s, "n/j.md", None, Some(2)).await);
        assert_eq!(upto["body"], "l1\nl2\n");
        let all = json_of(&read_lines(&s, "n/j.md", Some(1), Some(3)).await);
        assert_eq!(all["body"], "l1\nl2\nl3\n");
        assert_eq!(all["truncated"], false);
    }

    #[tokio::test]
    async fn get_lines_outside_the_note_or_combined_is_refused_with_a_reason() {
        let s = server();
        put_note(&s, "n/j.md", "l1\nl2\nl3\n", None).await.unwrap();
        let outside = error_json(&read_lines(&s, "n/j.md", Some(100), Some(200)).await);
        assert_eq!(outside["kind"], "Validation");
        assert_eq!(outside["reason"], "lines");
        assert_eq!(
            outside["detail"],
            "lines 100-200 are outside the note: it has 3 lines"
        );
        assert_eq!(
            outside["message"],
            "invalid lines: lines 100-200 are outside the note: it has 3 lines"
        );
        for (f, l) in [(Some(0), None), (Some(3), Some(2)), (None, Some(0))] {
            let b = error_json(&read_lines(&s, "n/j.md", f, l).await);
            assert_eq!(
                (b["kind"].as_str(), b["reason"].as_str()),
                (Some("Validation"), Some("lines"))
            );
        }
        let mixed = s
            .note_get(
                Parameters(GetParams {
                    path: "n/j.md".into(),
                    tail_lines: Some(1),
                    max_bytes: None,
                    first_line: Some(1),
                    last_line: None,
                    to_file: None,
                }),
                Extensions::default(),
            )
            .await
            .unwrap();
        let b = error_json(&mixed);
        assert_eq!(b["reason"], "lines");
    }

    #[tokio::test]
    async fn validation_bodies_name_their_reason() {
        let s = server();
        put_note(&s, "n/j.md", "x\n", None).await.unwrap();
        let tail = error_json(&read(&s, "n/j.md", Some(0), None).await);
        assert_eq!(tail["reason"], "tail");
        assert_eq!(tail["detail"], "tail_lines must be at least 1");
        let path = error_json(&read(&s, "../x", None, None).await);
        assert_eq!(path["reason"], "path");
        // a not-found or conflict carries no reason
        let missing = error_json(&read(&s, "n/none.md", None, None).await);
        assert_eq!(missing["kind"], "NotFound");
        assert!(missing.get("reason").is_none() && missing.get("detail").is_none());
        let conflict = error_json(&put_note(&s, "n/j.md", "y", None).await.unwrap());
        assert_eq!(conflict["kind"], "Conflict");
        assert_eq!(conflict["expected_version"], serde_json::Value::Null);
        assert!(conflict.get("expected_version").is_some());
        assert!(conflict.get("reason").is_none());
    }

    /// `note_list` of `prefix`.
    async fn list_of(
        s: &NoteletMcp,
        prefix: &str,
        filters: Option<Vec<FilterParam>>,
    ) -> serde_json::Value {
        json_of(
            &s.note_list(
                Parameters(ListParams {
                    prefix: Some(prefix.into()),
                    filters,
                    ..Default::default()
                }),
                Extensions::default(),
            )
            .await
            .unwrap(),
        )
    }

    #[tokio::test]
    async fn an_empty_list_names_what_is_nearby() {
        let s = server();
        put_note(&s, "projects/foo-proto/a.md", "x", None)
            .await
            .unwrap();

        // not empty: the old shape, no nearby
        let hit = list_of(&s, "projects/", None).await;
        assert_eq!(hit["items"].as_array().unwrap().len(), 1);
        assert!(hit.get("nearby").is_none());

        // empty, something near
        let near = list_of(&s, "projects/foo/", None).await;
        assert_eq!(near["items"], json!([]));
        assert_eq!(near["next_cursor"], serde_json::Value::Null);
        assert_eq!(near["nearby"], json!(["projects/foo-proto/"]));

        // empty, nothing near: nearby is there and empty
        let none = list_of(&s, "lists/x", None).await;
        assert_eq!(none["nearby"], json!([]));

        // the filter hid every note under the prefix: no nearby
        let filtered = list_of(
            &s,
            "projects/foo-proto/",
            Some(vec![FilterParam {
                field: FilterField::UpdatedBy,
                op: FilterOp::Eq,
                value: "nobody".into(),
            }]),
        )
        .await;
        assert_eq!(filtered["items"], json!([]));
        assert!(filtered.get("nearby").is_none());
    }

    #[tokio::test]
    async fn get_tail_through_the_tool() {
        let s = server();
        put_note(&s, "n/j.md", "l1\nl2\nl3\n", None).await.unwrap();

        let whole = json_of(&read(&s, "n/j.md", None, None).await);
        assert_eq!(whole["body"], "l1\nl2\nl3\n");
        assert_eq!(whole["size"], 9);
        assert_eq!(whole["truncated"], false);

        let r = read(&s, "n/j.md", Some(2), None).await;
        let t = json_of(&r);
        assert_eq!(t["body"], "l2\nl3\n");
        assert_eq!(t["size"], 9);
        assert_eq!(t["truncated"], true);
        assert_eq!(t["version"], 1);

        let c = json_of(&read(&s, "n/j.md", Some(3), Some(4)).await);
        assert_eq!(c["body"], "l3\n");
        assert_eq!(c["truncated"], true);
    }

    #[tokio::test]
    async fn get_tail_zero_is_validation() {
        let s = server();
        put_note(&s, "n/j.md", "x\n", None).await.unwrap();
        for (l, m) in [(Some(0), None), (None, Some(0))] {
            let r = read(&s, "n/j.md", l, m).await;
            assert_eq!(r.is_error, Some(true));
            let body: serde_json::Value = serde_json::from_str(&text_of(&r)).unwrap();
            assert_eq!(body["kind"], "Validation");
        }
    }

    #[tokio::test]
    async fn invalid_path_is_validation() {
        let s = server();
        let r = read(&s, "../etc", None, None).await;
        assert_eq!(r.is_error, Some(true));
        let body: serde_json::Value = serde_json::from_str(&text_of(&r)).unwrap();
        assert_eq!(body["kind"], "Validation");
    }

    #[tokio::test]
    async fn append_then_list_and_search() {
        let s = server();
        for line in ["alpha", "beta"] {
            s.note_append(
                Parameters(AppendParams {
                    path: "projects/x/journal.md".into(),
                    text: line.into(),
                }),
                Extensions::default(),
            )
            .await
            .unwrap();
        }
        let list = s
            .note_list(
                Parameters(ListParams {
                    prefix: Some("projects/".into()),
                    ..Default::default()
                }),
                Extensions::default(),
            )
            .await
            .unwrap();
        assert_ne!(list.is_error, Some(true));
        let found = s
            .note_search(
                Parameters(SearchParams {
                    text: "BETA".into(),
                    prefix: None,
                    limit: None,
                    cursor: None,
                }),
                Extensions::default(),
            )
            .await
            .unwrap();
        assert!(text_of(&found).contains("projects/x/journal.md"));
    }

    /// Header of the generated guide; free of any count on purpose.
    const TOOLS_GUIDE_HEAD: &str = "# Tools\n\nEvery tool the server offers, generated from the tool router. Run `just gen-docs` after changing a tool. The last four columns are the tool annotations in `tools/list`: `-` means the hint is not set because it only applies to a tool that is not read-only.\n\n";

    /// The first sentence of a tool description, as one table cell. Cuts at
    /// the first ". " outside backticks that is followed by an uppercase
    /// letter, or at the final ".". Newlines become spaces and `|` is escaped.
    fn first_sentence(desc: &str) -> String {
        let flat = desc.split_whitespace().collect::<Vec<_>>().join(" ");
        let chars: Vec<(usize, char)> = flat.char_indices().collect();
        let mut in_code = false;
        let mut end = flat.len();
        for (i, &(pos, c)) in chars.iter().enumerate() {
            if c == '`' {
                in_code = !in_code;
            } else if c == '.' && !in_code {
                match (chars.get(i + 1), chars.get(i + 2)) {
                    (None, _) => {
                        end = pos + 1;
                        break;
                    }
                    (Some((_, ' ')), Some((_, n))) if n.is_uppercase() => {
                        end = pos + 1;
                        break;
                    }
                    _ => {}
                }
            }
        }
        flat[..end].trim().replace('|', "\\|")
    }

    #[test]
    fn first_sentence_cuts_safely() {
        assert_eq!(first_sentence("Read it. Then more."), "Read it.");
        assert_eq!(
            first_sentence("Use e.g. a path. Then more."),
            "Use e.g. a path."
        );
        assert_eq!(first_sentence("Run `a. B` now. Next."), "Run `a. B` now.");
        assert_eq!(first_sentence("Line one.\nLine two."), "Line one.");
        assert_eq!(first_sentence("Line one.\r\nLine two."), "Line one.");
        assert_eq!(first_sentence("A.\n\nB."), "A.");
        assert_eq!(first_sentence("A.  B."), "A.");
        assert_eq!(first_sentence("No end"), "No end");
        assert_eq!(first_sentence("a | b. C"), "a \\| b.");
    }

    /// The names of the input properties of a tool.
    fn property_names(t: &rmcp::model::Tool) -> Vec<String> {
        t.input_schema
            .get("properties")
            .and_then(serde_json::Value::as_object)
            .map(|p| p.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// A hint as a table cell: `yes`, `no`, or `-` when the tool does not set
    /// it (it has no meaning for a read-only tool).
    fn hint(h: Option<bool>) -> &'static str {
        match h {
            Some(true) => "yes",
            Some(false) => "no",
            None => "-",
        }
    }

    /// The hint cell of a tool: the public router's value, followed by the
    /// local router's when that differs (`note_get` writes `to_file` there).
    fn hint_cell(
        public: Option<&rmcp::model::Tool>,
        local: &rmcp::model::Tool,
        pick: fn(&rmcp::model::ToolAnnotations) -> Option<bool>,
    ) -> String {
        let of = |t: &rmcp::model::Tool| t.annotations.as_ref().and_then(pick);
        let l = of(local);
        match public.map(of) {
            Some(p) if p != l => format!("{} (local: {})", hint(p), hint(l)),
            _ => hint(l).to_string(),
        }
    }

    /// Markdown table of the tool routers: one row per tool, sorted by name.
    /// The "local only" column is the difference between the local router and
    /// the public one: a tool the public router lacks is "the tool", otherwise
    /// the parameters it lacks. The hint columns are the annotations; where
    /// the local router differs from the public one the cell says so.
    fn render_tool_table() -> String {
        let mut tools = NoteletMcp::router_for(true).list_all();
        tools.sort_by(|a, b| a.name.cmp(&b.name));
        let public = NoteletMcp::router_for(false);
        let mut out = String::from(
            "| tool | does | local only | read-only | destructive | idempotent | open world |\n|---|---|---|---|---|---|---|\n",
        );
        for t in tools {
            let desc = t.description.as_deref().unwrap_or("");
            let cell = first_sentence(desc);
            assert_eq!(
                cell.matches('`').count() % 2,
                0,
                "unbalanced backticks in the first sentence of {}",
                t.name
            );
            let local_only = match public.get(&t.name) {
                None => "the tool".to_string(),
                Some(p) => {
                    let public_props = property_names(p);
                    let mut only: Vec<String> = property_names(&t)
                        .into_iter()
                        .filter(|n| !public_props.contains(n))
                        .collect();
                    only.sort();
                    only.iter()
                        .map(|n| format!("`{n}`"))
                        .collect::<Vec<_>>()
                        .join(", ")
                }
            };
            let sep = if local_only.is_empty() { "" } else { " " };
            let p = public.get(&t.name);
            let hints = [
                hint_cell(p, &t, |a| a.read_only_hint),
                hint_cell(p, &t, |a| a.destructive_hint),
                hint_cell(p, &t, |a| a.idempotent_hint),
                hint_cell(p, &t, |a| a.open_world_hint),
            ]
            .join(" | ");
            out.push_str(&format!(
                "| `{}` | {} |{sep}{local_only} | {hints} |\n",
                t.name, cell
            ));
        }
        out
    }

    /// Replace each file with its new content: write every `<file>.tmp`
    /// first, then rename each onto its file. On any failure the `.tmp`
    /// files are removed and the error returned.
    fn replace_files(files: &[(&std::path::Path, &str)]) -> std::io::Result<()> {
        let tmp_of = |path: &std::path::Path| {
            let mut name = path.file_name().expect("file name").to_os_string();
            name.push(".tmp");
            path.with_file_name(name)
        };
        let result = (|| {
            for (path, content) in files {
                std::fs::write(tmp_of(path), content)?;
            }
            for (path, _) in files {
                std::fs::rename(tmp_of(path), path)?;
            }
            Ok(())
        })();
        if result.is_err() {
            for (path, _) in files {
                let _ = std::fs::remove_file(tmp_of(path));
            }
        }
        result
    }

    /// Golden test: the guide file and the README block between the
    /// markers equal the rendered table. `NOTELET_UPDATE_DOCS=1` rewrites
    /// them; set it only through `just gen-docs`, never in a normal run.
    #[test]
    fn tool_docs_match_router() {
        const BEGIN: &str = "<!-- tools:begin -->";
        const END: &str = "<!-- tools:end -->";
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let guide_path = root.join("docs/guides/tools.md");
        let readme_path = root.join("../../README.md");
        let table = render_tool_table();
        let guide = format!("{TOOLS_GUIDE_HEAD}{table}");
        let readme = std::fs::read_to_string(&readme_path)
            .expect("read README.md")
            .replace("\r\n", "\n");
        assert_eq!(
            readme.matches(BEGIN).count(),
            1,
            "README.md needs exactly one begin marker"
        );
        assert_eq!(
            readme.matches(END).count(),
            1,
            "README.md needs exactly one end marker"
        );
        let b = readme.find(BEGIN).unwrap() + BEGIN.len();
        let e = readme.find(END).unwrap();
        assert!(b <= e, "README.md markers are out of order");
        let new_readme = format!("{}\n{}{}", &readme[..b], table, &readme[e..]);

        if std::env::var("NOTELET_UPDATE_DOCS").as_deref() == Ok("1") {
            replace_files(&[(&guide_path, &guide), (&readme_path, &new_readme)])
                .expect("rewrite the generated docs");
            eprintln!(
                "rewrote {} and {}",
                guide_path.display(),
                readme_path.display()
            );
            return;
        }
        let on_disk = std::fs::read_to_string(&guide_path)
            .unwrap_or_default()
            .replace("\r\n", "\n");
        assert_eq!(
            on_disk, guide,
            "docs/guides/tools.md is out of date; run `just gen-docs`"
        );
        assert_eq!(
            readme, new_readme,
            "the tool table in README.md is out of date; run `just gen-docs`"
        );
    }
}

#[cfg(test)]
mod boundary_tests {
    use super::*;
    use crate::auth::{digest, Actor, Grant, Resolver, TokenTable};
    use axum::body::Body;
    use axum::http::{header, Request, StatusCode};
    use notelet_core::{MemorySpaces, SpaceService};
    use serde_json::{json, Value};
    use tower::ServiceExt;

    const TOKEN: &str = "secret";
    // base64("anyone:secret")
    const BASIC_GOOD: &str = "Basic YW55b25lOnNlY3JldA==";

    fn config() -> Config {
        Config {
            bind: "127.0.0.1:0".parse().unwrap(),
            actor: "fallback".into(),
            file_root: None,
        }
    }

    fn name(s: &str) -> SpaceName {
        SpaceName::parse(s).unwrap()
    }

    /// A memory store with the spaces the entries name (`(token, space,
    /// actor)`), and the router that serves them with those tokens.
    async fn world(entries: &[(&str, &str, &str)]) -> (axum::Router, SpaceService) {
        let spaces = SpaceService::new(Arc::new(MemorySpaces::default()));
        let mut table = TokenTable::default();
        for (token, space, actor) in entries {
            if spaces.open(&name(space)).await.is_err() {
                spaces.create(&name(space)).await.unwrap();
            }
            assert!(table.insert(
                digest(token),
                Grant::for_test(name(space), Actor::new(actor)),
            ));
        }
        let resolver = Resolver::open(table, &spaces).await.unwrap();
        let access = Access::Tokens {
            resolver: Arc::new(resolver),
            login: None,
        };
        (build_router(&access, &config()), spaces)
    }

    /// The service of `space` in the memory store.
    async fn notes_of(spaces: &SpaceService, space: &str) -> NoteService {
        spaces.open(&name(space)).await.unwrap().notes
    }

    async fn app() -> axum::Router {
        world(&[(TOKEN, "alpha", "test")]).await.0
    }

    async fn status(method: &str, uri: &str, auth: Option<&str>) -> StatusCode {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, "localhost");
        if let Some(a) = auth {
            req = req.header(header::AUTHORIZATION, a);
        }
        app()
            .await
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap()
            .status()
    }

    #[tokio::test]
    async fn healthz_needs_no_credentials() {
        assert_eq!(status("GET", "/healthz", None).await, StatusCode::OK);
    }

    #[tokio::test]
    async fn basic_does_not_satisfy_the_mcp_bearer_check() {
        assert_eq!(
            status("POST", "/mcp", Some(BASIC_GOOD)).await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(status("POST", "/mcp", None).await, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn bearer_does_not_satisfy_the_ui_basic_check() {
        let bearer = format!("Bearer {TOKEN}");
        assert_eq!(
            status("GET", "/ui/s/alpha/", Some(&bearer)).await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            status("GET", "/ui/s/alpha/", Some(BASIC_GOOD)).await,
            StatusCode::OK
        );
    }

    /// One JSON-RPC POST to `/mcp` with `token`; answers the status, the
    /// session id header if any, and the JSON body (`null` when empty).
    async fn rpc(
        app: &axum::Router,
        token: &str,
        session: Option<&str>,
        body: Value,
    ) -> (StatusCode, Option<String>, Value) {
        rpc_at(app, "/mcp", Some(token), session, body).await
    }

    /// [`rpc`] to `path`, with `token` as the bearer when given.
    async fn rpc_at(
        app: &axum::Router,
        path: &str,
        token: Option<&str>,
        session: Option<&str>,
        body: Value,
    ) -> (StatusCode, Option<String>, Value) {
        let mut req = Request::builder()
            .method("POST")
            .uri(path)
            .header(header::HOST, "localhost")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json, text/event-stream");
        if let Some(token) = token {
            req = req.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        if let Some(sid) = session {
            req = req.header("mcp-session-id", sid);
            req = req.header("mcp-protocol-version", "2025-11-25");
        }
        let resp = app
            .clone()
            .oneshot(req.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let status = resp.status();
        let sid = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .unwrap();
        // a JSON body, or the `data:` events of an event stream
        let text = String::from_utf8_lossy(&bytes);
        let value = serde_json::from_str(&text).unwrap_or_else(|_| {
            text.lines()
                .filter_map(|l| l.strip_prefix("data:"))
                .filter_map(|d| serde_json::from_str::<Value>(d.trim()).ok())
                .find(|v| v.get("result").is_some() || v.get("error").is_some())
                .unwrap_or(Value::Null)
        });
        (status, sid, value)
    }

    /// The `initialize` request of a test client.
    fn initialize() -> Value {
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {"name": "test", "version": "0"}
        }})
    }

    /// Open an MCP session with `token` at `path` (initialize + initialized).
    async fn open_session_at(app: &axum::Router, path: &str, token: &str) -> String {
        let (st, sid, init) = rpc_at(app, path, Some(token), None, initialize()).await;
        assert_eq!(st, StatusCode::OK, "{init}");
        let sid = sid.expect("session id");
        let (st, _, _) = rpc_at(
            app,
            path,
            Some(token),
            Some(&sid),
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        )
        .await;
        assert_eq!(st, StatusCode::ACCEPTED);
        sid
    }

    /// One `tools/call` at `path` that must succeed; its answer.
    async fn call_at(
        app: &axum::Router,
        path: &str,
        token: &str,
        sid: &str,
        name: &str,
        args: Value,
    ) -> Value {
        let (st, _, v) = rpc_at(
            app,
            path,
            Some(token),
            Some(sid),
            json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call",
                   "params": {"name": name, "arguments": args}}),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_ne!(v["result"]["isError"], true, "{v}");
        answer(&v)
    }

    /// Open an MCP session with `token` (initialize + initialized).
    async fn open_session(app: &axum::Router, token: &str) -> String {
        let (st, sid, init) = rpc(
            app,
            token,
            None,
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "test", "version": "0"}
            }}),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{init}");
        let sid = sid.expect("session id");
        let (st, _, _) = rpc(
            app,
            token,
            Some(&sid),
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        )
        .await;
        assert_eq!(st, StatusCode::ACCEPTED);
        sid
    }

    async fn call_tool(
        app: &axum::Router,
        token: &str,
        sid: &str,
        id: u64,
        name: &str,
        args: Value,
    ) -> Value {
        let (st, _, v) = rpc(
            app,
            token,
            Some(sid),
            json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
                   "params": {"name": name, "arguments": args}}),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_ne!(v["result"]["isError"], true, "{v}");
        v
    }

    async fn updated_by(svc: &NoteService, path: &str) -> String {
        svc.read(path, &ReadRequest::default())
            .await
            .unwrap()
            .updated_by
    }

    #[tokio::test]
    async fn updated_by_is_the_actor_of_the_token_on_each_write() {
        let (app, spaces) =
            world(&[("token-a", "alpha", "alice"), ("token-b", "alpha", "bob")]).await;
        let svc = notes_of(&spaces, "alpha").await;
        let a = open_session(&app, "token-a").await;
        let b = open_session(&app, "token-b").await;

        call_tool(
            &app,
            "token-a",
            &a,
            2,
            "note_put",
            json!({"path": "n/put.md", "body": "x"}),
        )
        .await;
        call_tool(
            &app,
            "token-b",
            &b,
            2,
            "note_put",
            json!({"path": "n/put-b.md", "body": "x"}),
        )
        .await;
        assert_eq!(updated_by(&svc, "n/put.md").await, "alice");
        assert_eq!(updated_by(&svc, "n/put-b.md").await, "bob");

        // the actor follows the credential of each request, not the session:
        // bob appends to alice's note over alice's session id.
        call_tool(
            &app,
            "token-b",
            &a,
            3,
            "note_append",
            json!({"path": "n/put.md", "text": "y"}),
        )
        .await;
        assert_eq!(updated_by(&svc, "n/put.md").await, "bob");
        call_tool(
            &app,
            "token-a",
            &a,
            4,
            "note_append",
            json!({"path": "n/app.md", "text": "y"}),
        )
        .await;
        assert_eq!(updated_by(&svc, "n/app.md").await, "alice");

        // core does not record who deleted: the kept revision carries the
        // last writer (alice); delete's actor is only on the span (see below)
        call_tool(
            &app,
            "token-b",
            &b,
            3,
            "note_delete",
            json!({"path": "n/app.md", "expected_version": 1}),
        )
        .await;
        let hist = svc.history("n/app.md", None, false).await.unwrap();
        let notelet_core::service::History::Meta(revs) = hist else {
            panic!("meta history expected")
        };
        assert_eq!(revs[0].updated_by, "alice");
    }

    thread_local! {
        /// Actors recorded on spans by the current thread. Per thread, so
        /// concurrently running tests never see each other's spans.
        static ACTORS: std::cell::RefCell<Vec<String>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    /// Records the `actor` field of every span the current thread records.
    struct ActorSpy;

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for ActorSpy {
        fn on_record(
            &self,
            _id: &tracing::span::Id,
            values: &tracing::span::Record<'_>,
            _ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            struct V;
            impl tracing::field::Visit for V {
                fn record_str(&mut self, f: &tracing::field::Field, v: &str) {
                    if f.name() == "actor" {
                        ACTORS.with(|a| a.borrow_mut().push(v.to_string()));
                    }
                }
                fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
            }
            values.record(&mut V);
        }
    }

    /// Installs the spy as the process-wide subscriber, once.
    ///
    /// A scoped `set_default` subscriber is not enough here. Tracing caches
    /// each callsite's interest the first time any thread reaches it. While
    /// only one dispatcher is registered (tracing-core `Rebuilder::JustOne`),
    /// that cache is built from the reaching thread's default only. Another
    /// test that reaches `note_delete` first with no subscriber caches
    /// "never", so this thread's span is disabled and `actor` is never
    /// recorded. A global subscriber is every thread's default, so no thread
    /// can cache "never". A later scoped subscriber elsewhere makes tracing
    /// combine interests across all dispatchers ("sometimes"), and this
    /// thread still uses the global one, so adding one does not reopen the
    /// race.
    ///
    /// `ACTORS` is thread-local and recording happens on the calling thread,
    /// so the call under test must run on the test thread (a current_thread
    /// `#[tokio::test]`, not inside `tokio::spawn`).
    ///
    /// Do not install a `Dispatch::none()` or `from_static` scoped default in
    /// this binary: it raises the scoped count without registering and would
    /// bring back the `JustOne` path.
    fn install_actor_spy() {
        use tracing_subscriber::layer::SubscriberExt;
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::subscriber::set_global_default(tracing_subscriber::registry().with(ActorSpy))
                .expect("no other test installs a global subscriber");
        });
    }

    #[tokio::test]
    async fn delete_actor_is_recorded_on_the_span() {
        install_actor_spy();
        ACTORS.with(|a| a.borrow_mut().clear());
        // the call carries the Bound of a token of `bob`, as the middleware leaves it
        let bound = crate::auth::testing::bound("alpha", "bob");
        bound
            .notes()
            .put("n/d.md", "x", None, "alice")
            .await
            .unwrap();
        let s = NoteletMcp::new(Binding::PerRequest);
        let mut ext = Extensions::default();
        ext.insert(
            Request::builder()
                .extension(bound)
                .body(())
                .unwrap()
                .into_parts()
                .0,
        );
        s.note_delete(
            Parameters(DeleteParams {
                path: "n/d.md".into(),
                expected_version: Some(1),
            }),
            ext,
        )
        .await
        .unwrap();
        assert_eq!(ACTORS.with(|a| a.borrow().clone()), vec!["bob".to_string()]);
    }

    #[tokio::test]
    async fn unknown_token_is_401_and_writes_nothing() {
        let (app, spaces) = world(&[("token-a", "alpha", "alice")]).await;
        let svc = notes_of(&spaces, "alpha").await;
        let sid = open_session(&app, "token-a").await;
        let (st, _, _) = rpc(
            &app,
            "token-evil",
            Some(&sid),
            json!({"jsonrpc": "2.0", "id": 9, "method": "tools/call",
                   "params": {"name": "note_put",
                              "arguments": {"path": "n/x.md", "body": "x"}}}),
        )
        .await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
        assert!(svc.read("n/x.md", &ReadRequest::default()).await.is_err());
    }

    #[tokio::test]
    async fn legacy_single_token_writes_as_the_fallback_actor() {
        // what `from_env` builds for NOTELET_TOKEN alone (see config tests)
        let (app, spaces) = world(&[("legacy", "alpha", "fallback")]).await;
        let svc = notes_of(&spaces, "alpha").await;
        let sid = open_session(&app, "legacy").await;
        call_tool(
            &app,
            "legacy",
            &sid,
            2,
            "note_put",
            json!({"path": "n/l.md", "body": "x"}),
        )
        .await;
        assert_eq!(updated_by(&svc, "n/l.md").await, "fallback");
    }

    #[tokio::test]
    async fn without_http_parts_the_fallback_actor_is_used() {
        // stdio, and a tokenless loopback `serve`: nothing in the extensions
        let bound = crate::auth::testing::bound("alpha", "fallback");
        let svc = bound.notes().clone();
        let s = NoteletMcp::new(Binding::Fixed(bound));
        s.note_put(
            Parameters(PutParams {
                path: "n/s.md".into(),
                body: Some("x".into()),
                from_file: None,
                expected_version: None,
                on_conflict: None,
            }),
            Extensions::default(),
        )
        .await
        .unwrap();
        assert_eq!(updated_by(&svc, "n/s.md").await, "fallback");

        // parts present but no actor (the middleware did not run)
        let mut ext = Extensions::default();
        ext.insert(Request::builder().body(()).unwrap().into_parts().0);
        s.note_append(
            Parameters(AppendParams {
                path: "n/s.md".into(),
                text: "y".into(),
            }),
            ext,
        )
        .await
        .unwrap();
        assert_eq!(updated_by(&svc, "n/s.md").await, "fallback");
    }

    /// The JSON a successful `tools/call` answered (its one text block).
    fn answer(v: &Value) -> Value {
        let text = v["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("no text block in {v}"));
        serde_json::from_str(text).unwrap()
    }

    /// Two spaces, one token each (`token-a` -> alpha as alice, `token-b` ->
    /// beta as bob), and one more token of alpha (`token-a2`, carol).
    async fn two_spaces() -> (axum::Router, SpaceService) {
        world(&[
            ("token-a", "alpha", "alice"),
            ("token-b", "beta", "bob"),
            ("token-a2", "alpha", "carol"),
        ])
        .await
    }

    #[tokio::test]
    async fn space_current_answers_per_token() {
        let (app, _spaces) = two_spaces().await;
        let a = open_session(&app, "token-a").await;
        let b = open_session(&app, "token-b").await;
        let sa = answer(&call_tool(&app, "token-a", &a, 2, "space_current", json!({})).await);
        let sb = answer(&call_tool(&app, "token-b", &b, 2, "space_current", json!({})).await);
        assert_eq!(sa["name"], "alpha");
        assert_eq!(sb["name"], "beta");
        assert_ne!(sa["id"], sb["id"]);
        // a second token of the same space is in the same space
        let a2 = open_session(&app, "token-a2").await;
        let sa2 = answer(&call_tool(&app, "token-a2", &a2, 2, "space_current", json!({})).await);
        assert_eq!(sa2, sa);
    }

    #[tokio::test]
    async fn a_token_reads_only_its_own_space_through_every_read_tool() {
        let (app, spaces) = two_spaces().await;
        let (a, b) = (
            open_session(&app, "token-a").await,
            open_session(&app, "token-b").await,
        );
        // the same path in both spaces is two notes
        call_tool(
            &app,
            "token-a",
            &a,
            2,
            "note_put",
            json!({"path": "n/same.md", "body": "needle in alpha"}),
        )
        .await;
        call_tool(
            &app,
            "token-b",
            &b,
            2,
            "note_put",
            json!({"path": "n/same.md", "body": "needle in beta"}),
        )
        .await;
        call_tool(
            &app,
            "token-a",
            &a,
            3,
            "note_put",
            json!({"path": "n/only-a.md", "body": "needle only alpha"}),
        )
        .await;
        assert_eq!(
            notes_of(&spaces, "alpha")
                .await
                .get("n/same.md")
                .await
                .unwrap()
                .body,
            "needle in alpha"
        );
        assert_eq!(
            notes_of(&spaces, "beta")
                .await
                .get("n/same.md")
                .await
                .unwrap()
                .body,
            "needle in beta"
        );

        // alpha replaces its note once: alpha has a revision of `n/same.md`,
        // beta, which only created it, has none
        call_tool(
            &app,
            "token-a",
            &a,
            4,
            "note_put",
            json!({"path": "n/same.md", "body": "needle in alpha, second", "expected_version": 1}),
        )
        .await;

        for (token, sid, own_body, revisions) in [
            ("token-a", &a, "needle in alpha, second", 1),
            ("token-b", &b, "needle in beta", 0),
        ] {
            let got = answer(
                &call_tool(
                    &app,
                    token,
                    sid,
                    10,
                    "note_get",
                    json!({"path": "n/same.md"}),
                )
                .await,
            );
            assert_eq!(got["body"], own_body);
            let hist = answer(
                &call_tool(
                    &app,
                    token,
                    sid,
                    11,
                    "note_history",
                    json!({"path": "n/same.md"}),
                )
                .await,
            );
            let hist = hist.as_array().expect("a list of revisions");
            assert_eq!(hist.len(), revisions, "{token}: {hist:?}");
            if revisions == 1 {
                assert_eq!(hist[0]["body"], "needle in alpha");
            }
            let found = answer(
                &call_tool(
                    &app,
                    token,
                    sid,
                    12,
                    "note_search",
                    json!({"text": "needle"}),
                )
                .await,
            );
            let dumped = answer(&call_tool(&app, token, sid, 13, "note_dump", json!({})).await);
            let listed = answer(&call_tool(&app, token, sid, 14, "note_list", json!({})).await);
            for (what, v) in [("search", &found), ("dump", &dumped), ("list", &listed)] {
                let text = v.to_string();
                assert!(
                    !text.contains("needle in beta") || own_body.contains("beta"),
                    "{what}: {text}"
                );
                assert!(
                    !text.contains("needle in alpha") || own_body.contains("alpha"),
                    "{what}: {text}"
                );
            }
        }
        // beta cannot see what only alpha has, by any tool
        let b_list = answer(&call_tool(&app, "token-b", &b, 20, "note_list", json!({})).await);
        assert!(!b_list.to_string().contains("only-a"), "{b_list}");
        let b_dump = answer(&call_tool(&app, "token-b", &b, 21, "note_dump", json!({})).await);
        assert!(!b_dump.to_string().contains("only-a"), "{b_dump}");
        let b_found = answer(
            &call_tool(
                &app,
                "token-b",
                &b,
                22,
                "note_search",
                json!({"text": "alpha"}),
            )
            .await,
        );
        assert!(!b_found.to_string().contains("only-a"), "{b_found}");
        let (st, _, v) = rpc(
            &app,
            "token-b",
            Some(&b),
            json!({"jsonrpc": "2.0", "id": 23, "method": "tools/call",
                   "params": {"name": "note_get", "arguments": {"path": "n/only-a.md"}}}),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v["result"]["isError"], true, "{v}");
        let err: Value =
            serde_json::from_str(v["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(err["kind"], "NotFound");
    }

    /// One MCP session, two tokens: each call is resolved by its own
    /// request's token, so the session that was opened by alpha's token
    /// reaches beta when beta's token is presented, and writes as bob.
    #[tokio::test]
    async fn within_one_session_two_tokens_resolve_to_two_spaces() {
        let (app, spaces) = two_spaces().await;
        let a = open_session(&app, "token-a").await;

        let here = answer(&call_tool(&app, "token-a", &a, 2, "space_current", json!({})).await);
        let there = answer(&call_tool(&app, "token-b", &a, 3, "space_current", json!({})).await);
        assert_eq!(here["name"], "alpha");
        assert_eq!(there["name"], "beta");

        call_tool(
            &app,
            "token-b",
            &a,
            4,
            "note_put",
            json!({"path": "n/cross.md", "body": "from the beta token"}),
        )
        .await;
        let alpha = notes_of(&spaces, "alpha").await;
        let beta = notes_of(&spaces, "beta").await;
        assert!(
            alpha.get("n/cross.md").await.is_err(),
            "alpha was not touched"
        );
        let note = beta.get("n/cross.md").await.unwrap();
        assert_eq!(
            (note.body.as_str(), note.updated_by.as_str()),
            ("from the beta token", "bob")
        );
    }

    /// `/mcp/s/<space>` with a token of that space is the same server as
    /// `/mcp`: it answers that space and writes there.
    #[tokio::test]
    async fn a_url_space_serves_a_token_of_that_space() {
        let (app, spaces) = two_spaces().await;
        for path in ["/mcp/s/alpha", "/mcp/s/alpha/"] {
            let sid = open_session_at(&app, path, "token-a").await;
            let here = call_at(&app, path, "token-a", &sid, "space_current", json!({})).await;
            assert_eq!(here["name"], "alpha", "{path}");
        }
        let sid = open_session_at(&app, "/mcp/s/beta", "token-b").await;
        call_at(
            &app,
            "/mcp/s/beta",
            "token-b",
            &sid,
            "note_put",
            json!({"path": "n/url.md", "body": "by url"}),
        )
        .await;
        let note = notes_of(&spaces, "beta")
            .await
            .get("n/url.md")
            .await
            .unwrap();
        assert_eq!(
            (note.body.as_str(), note.updated_by.as_str()),
            ("by url", "bob")
        );
        assert!(notes_of(&spaces, "alpha")
            .await
            .get("n/url.md")
            .await
            .is_err());
    }

    /// The URL's space must be the token's: a token of another space, a
    /// space that does not exist, a string that is not a space name, a URL
    /// that names no one space and a missing or unknown token all get the
    /// same `401`, so the answer says nothing about which spaces exist. None
    /// of them is served in the token's own space.
    #[tokio::test]
    async fn a_url_space_refuses_everything_but_a_token_of_that_space() {
        let (app, _spaces) = two_spaces().await;
        let refused = |path: &'static str, token: Option<&'static str>| {
            let app = app.clone();
            async move {
                let resp = app
                    .oneshot({
                        let mut req = Request::builder()
                            .method("POST")
                            .uri(path)
                            .header(header::HOST, "localhost")
                            .header(header::CONTENT_TYPE, "application/json")
                            .header(header::ACCEPT, "application/json, text/event-stream");
                        if let Some(t) = token {
                            req = req.header(header::AUTHORIZATION, format!("Bearer {t}"));
                        }
                        req.body(Body::from(initialize().to_string())).unwrap()
                    })
                    .await
                    .unwrap();
                let status = resp.status();
                let body = axum::body::to_bytes(resp.into_body(), 1 << 16)
                    .await
                    .unwrap();
                (status, String::from_utf8_lossy(&body).into_owned())
            }
        };
        let unknown = refused("/mcp/s/alpha", Some("token-evil")).await;
        assert_eq!(unknown.0, StatusCode::UNAUTHORIZED);
        for (path, token) in [
            ("/mcp/s/alpha", Some("token-b")),
            ("/mcp/s/beta", Some("token-a")),
            ("/mcp/s/gamma", Some("token-a")),
            ("/mcp/s/Alpha", Some("token-a")),
            ("/mcp/s/alpha", None),
            ("/mcp/s/gamma", None),
            ("/mcp/s", Some("token-a")),
            ("/mcp/s/", Some("token-a")),
            ("/mcp/s/alpha/x", Some("token-a")),
            ("/mcp/s//alpha", Some("token-a")),
        ] {
            assert_eq!(refused(path, token).await, unknown, "{path} {token:?}");
        }
    }

    /// The URL is checked on every request, not only when the session is
    /// opened: a call over a session of `/mcp/s/alpha` with beta's token is
    /// refused and writes nothing anywhere.
    #[tokio::test]
    async fn a_url_space_is_checked_on_every_call_of_a_session() {
        let (app, spaces) = two_spaces().await;
        let sid = open_session_at(&app, "/mcp/s/alpha", "token-a").await;
        let (st, _, _) = rpc_at(
            &app,
            "/mcp/s/alpha",
            Some("token-b"),
            Some(&sid),
            json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
                   "params": {"name": "note_put",
                              "arguments": {"path": "n/x.md", "body": "x"}}}),
        )
        .await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
        for space in ["alpha", "beta"] {
            assert!(notes_of(&spaces, space).await.get("n/x.md").await.is_err());
        }
        // a token of alpha other than the one that opened the session is fine
        let here = call_at(
            &app,
            "/mcp/s/alpha",
            "token-a2",
            &sid,
            "space_current",
            json!({}),
        )
        .await;
        assert_eq!(here["name"], "alpha");
    }

    /// Without tokens (loopback, one fixed space) the URL's space must be the
    /// fixed one: another is `404` (there is no secret to keep), after the
    /// loopback `Host` check. `/mcp` is unchanged.
    #[tokio::test]
    async fn without_tokens_a_url_space_must_be_the_fixed_space() {
        let spaces = SpaceService::new(Arc::new(MemorySpaces::default()));
        spaces.create(&name("alpha")).await.unwrap();
        spaces.create(&name("beta")).await.unwrap();
        let bound = Bound::open(&spaces, &name("alpha"), Actor::new("local"))
            .await
            .unwrap();
        let app = build_router(&Access::Open(bound), &config());
        let post = |path: &'static str, host: &'static str| {
            let app = app.clone();
            async move {
                app.oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(path)
                        .header(header::HOST, host)
                        .header(header::CONTENT_TYPE, "application/json")
                        .header(header::ACCEPT, "application/json, text/event-stream")
                        .body(Body::from(initialize().to_string()))
                        .unwrap(),
                )
                .await
                .unwrap()
                .status()
            }
        };
        assert_eq!(post("/mcp/s/alpha", "localhost").await, StatusCode::OK);
        assert_eq!(post("/mcp", "localhost").await, StatusCode::OK);
        for other in ["/mcp/s/beta", "/mcp/s/gamma", "/mcp/s/", "/mcp/s/alpha/x"] {
            assert_eq!(
                post(other, "localhost").await,
                StatusCode::NOT_FOUND,
                "{other}"
            );
        }
        assert_eq!(
            post("/mcp/s/alpha", "evil.example").await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            post("/mcp/s/beta", "evil.example").await,
            StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    async fn a_per_request_server_refuses_a_call_without_a_resolved_space() {
        let s = NoteletMcp::new(Binding::PerRequest);
        // no HTTP request at all, and a request the middleware did not touch
        let none = || Extensions::default();
        let untouched = || {
            let mut ext = Extensions::default();
            ext.insert(Request::builder().body(()).unwrap().into_parts().0);
            ext
        };
        let makers: [&dyn Fn() -> Extensions; 2] = [&none, &untouched];
        for make in makers {
            // a read, a write and the space tool: none falls back to a space
            assert!(s
                .note_get(
                    Parameters(GetParams {
                        path: "n/a.md".into(),
                        tail_lines: None,
                        max_bytes: None,
                        first_line: None,
                        last_line: None,
                        to_file: None,
                    }),
                    make(),
                )
                .await
                .is_err());
            assert!(s
                .note_append(
                    Parameters(AppendParams {
                        path: "n/a.md".into(),
                        text: "x".into(),
                    }),
                    make(),
                )
                .await
                .is_err());
            assert!(s.space_current(make()).await.is_err());
        }
    }
}

#[cfg(test)]
mod file_tests;
