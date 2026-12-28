//! Packaged history RPC with a fixed host-installed chain binding.

use std::{
    io::{self, Read, Write},
    path::PathBuf,
};

use editchain_engine::queries::ChainQueries;
use idle_history::binding::RepositoryChainBinding;
use serde::{Deserialize, Serialize};

use super::{Failure, FailureCode, Preview, Request, Source, prepare, validate_binding};

const MAX_REQUEST: usize = 8 * 1024 * 1024;
const MAX_RESPONSE: usize = 64 * 1024 * 1024;

/// Storage locations supplied by the trusted host, never by an action request.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    /// Logical repository selection attached to both sources.
    pub repository: RepositoryChainBinding,
    /// Absolute current-chain directory on the file-owning host.
    pub chain_directory: PathBuf,
    /// Explicit retained source, including its own blobs if content is needed.
    pub retained_directory: Option<PathBuf>,
    /// Explicit checkout root for live Git reads; absent for chain-only hosts.
    #[serde(default)]
    pub repository_directory: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    id: u64,
    body: serde_json::Value,
}

#[derive(Serialize)]
struct Response {
    id: u64,
    body: ResponseBody,
}

// Serialize complete typed results directly; a JSON value per binary byte would
// multiply native memory use before the transport can enforce its response limit.
#[derive(Serialize)]
#[serde(untagged)]
enum ResponseBody {
    Capabilities(Result<Capabilities, Failure>),
    Query(Box<idle_history::query::QueryOutput>),
    Projection(Box<idle_history::projections::ProjectionOutput>),
    Native(Box<Result<Preview, Failure>>),
    Activity(Box<Result<crate::activity::Preview, Failure>>),
}

#[derive(Serialize)]
struct Capabilities {
    timeline: u32,
    operation_json: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ActivityRequest {
    activity: crate::activity::Request,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QueryRequest {
    binding: RepositoryChainBinding,
    query: idle_history::query::Query,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectionRequest {
    binding: RepositoryChainBinding,
    projection: idle_history::projections::ProjectionQuery,
    #[serde(default)]
    inputs: Option<Vec<idle_protocol::v1::projections::ProjectionInput>>,
}

fn execute_body(binding: &Binding, body: serde_json::Value) -> ResponseBody {
    if body == serde_json::json!({ "capabilities": true }) {
        ResponseBody::Capabilities(Ok(Capabilities {
            timeline: idle_history::timeline::VERSION,
            operation_json: true,
        }))
    } else if body.get("projection").is_some() {
        let result = serde_json::from_value::<ProjectionRequest>(body)
            .map_err(|_error| idle_history::query::Error {
                message: "Invalid projection query.".to_owned(),
            })
            .and_then(|request| read_projection(binding, &request));
        ResponseBody::Projection(Box::new(result))
    } else if body.get("activity").is_some() {
        let result = serde_json::from_value::<ActivityRequest>(body)
            .map_err(|_error| {
                Failure::new(FailureCode::InvalidReference, "Invalid activity request.")
            })
            .and_then(|request| read_activity(binding, &request.activity));
        ResponseBody::Activity(Box::new(result))
    } else if body.get("query").is_some() {
        let result = serde_json::from_value::<QueryRequest>(body)
            .map_err(|_error| idle_history::query::Error {
                message: "Invalid history query.".to_owned(),
            })
            .and_then(|request| read_query(binding, &request.binding, &request.query));
        ResponseBody::Query(Box::new(result))
    } else {
        let result = serde_json::from_value(body)
            .map_err(|_error| {
                Failure::new(
                    FailureCode::InvalidReference,
                    "Invalid native history request.",
                )
            })
            .and_then(|request| execute(binding, &request));
        ResponseBody::Native(Box::new(result))
    }
}

fn read_query(
    binding: &Binding,
    repository: &RepositoryChainBinding,
    query: &idle_history::query::Query,
) -> idle_history::query::QueryOutput {
    let failure = |message: &str| idle_history::query::Error {
        message: message.to_owned(),
    };
    if repository != &binding.repository || query.chain != binding.repository.chain {
        return Err(failure(
            "The query belongs to a different repository or chain.",
        ));
    }
    if !binding.chain_directory.is_dir() {
        return Err(failure("The bound history source is unavailable."));
    }
    if let idle_history::query::QueryAction::Commit { repository, oid } = &query.action {
        return crate::git::document(binding, repository, oid)
            .map_err(idle_history::query::Error::new);
    }
    if let idle_history::query::QueryAction::CommitFile { change } = &query.action {
        return crate::git::files::document(binding, change)
            .map_err(idle_history::query::Error::new);
    }
    if let idle_history::query::QueryAction::Timeline(request) = &query.action {
        return crate::timeline::execute(binding, request)
            .map(|result| idle_history::query::QueryResult::Timeline(Box::new(result)))
            .map_err(|error| {
                if error.kind() == io::ErrorKind::WouldBlock {
                    // Keep the released adapter's bounded storage retry behavior.
                    failure("Unable to read the bound history source.")
                } else {
                    idle_history::query::Error::new(error)
                }
            });
    }
    let mut queries = ChainQueries::open(&binding.chain_directory)
        .map_err(|_error| failure("Unable to read the bound history source."))?;
    crate::query::execute(&mut queries, &binding.repository.chain, query)
}

fn read_projection(
    binding: &Binding,
    request: &ProjectionRequest,
) -> idle_history::projections::ProjectionOutput {
    let failure = |message: &str| idle_history::query::Error {
        message: message.to_owned(),
    };
    if request.binding != binding.repository
        || request.projection.context.workspace != binding.repository.workspace_id
        || request.projection.context.chain != binding.repository.chain
    {
        return Err(failure(
            "The projection belongs to a different repository or chain.",
        ));
    }
    if !binding.chain_directory.is_dir() {
        return Err(failure("The bound history source is unavailable."));
    }
    let mut queries = ChainQueries::open(&binding.chain_directory)
        .map_err(|_error| failure("Unable to read the bound history source."))?;
    crate::projections::execute(
        &mut queries,
        &binding.repository.chain,
        &request.projection,
        &RepositoryMapper {
            inputs: request.inputs.as_deref(),
        },
    )
}

struct RepositoryMapper<'a> {
    inputs: Option<&'a [idle_protocol::v1::projections::ProjectionInput]>,
}

impl crate::projections::ProjectionMapper for RepositoryMapper<'_> {
    fn inputs(
        &self,
        queries: &ChainQueries,
        read: &crate::projections::ProjectionRead,
    ) -> Result<Vec<idle_protocol::v1::projections::ProjectionInput>, idle_history::query::Error>
    {
        let Some(inputs) = self.inputs else {
            let mut inputs = crate::projections::UnavailableMapper.inputs(queries, read)?;
            for input in &mut inputs {
                for gap in &mut input.gaps {
                    gap.message = "The repository reader is unavailable. Refresh repository to retry; local Activity remains readable.".into();
                }
            }
            return Ok(inputs);
        };
        Ok(idle_repository::checked_inputs(queries, inputs))
    }
}

/// Serve length-prefixed JSON until the host closes standard input.
/// Index handles are released after each read so other engine consumers can
/// use the same derived checkpoint between native actions.
///
/// # Errors
/// Returns malformed framing, invalid installation or transport I/O errors.
pub fn serve(mut input: impl Read, mut output: impl Write, binding: &Binding) -> io::Result<()> {
    let service = Service::new(binding.clone())?;
    while let Some(bytes) = idle_host_io::read_frame(&mut input, MAX_REQUEST)? {
        let bytes = service.handle(&bytes)?;
        idle_host_io::write_frame(&mut output, &bytes, MAX_RESPONSE)?;
    }
    Ok(())
}

/// A history reader bound to one host-installed repository and its retained source.
#[derive(Debug)]
pub struct Service {
    binding: Binding,
}

impl Service {
    /// Validate immutable storage bindings without opening a query or retaining a lock.
    /// # Errors
    /// Rejects invalid repository bindings and relative storage directories.
    pub fn new(binding: Binding) -> io::Result<Self> {
        validate_binding(&binding.repository).map_err(io::Error::other)?;
        if !binding.chain_directory.is_absolute()
            || binding
                .repository_directory
                .as_ref()
                .is_some_and(|path| !path.is_absolute())
            || binding
                .retained_directory
                .as_ref()
                .is_some_and(|path| !path.is_absolute())
        {
            return Err(io::Error::other(
                "history sources require absolute directories",
            ));
        }
        Ok(Self { binding })
    }

    /// Read through the installed Git and history sources without a JSON round trip.
    /// In-process callers own their payload size limits. The framed service keeps
    /// its separate request and response limits.
    ///
    /// # Errors
    /// Rejects a different checkout or chain, invalid queries, and unavailable records.
    pub fn query(
        &self,
        repository: &RepositoryChainBinding,
        query: &idle_history::query::Query,
    ) -> idle_history::query::QueryOutput {
        read_query(&self.binding, repository, query)
    }

    /// Resolve the exact record and digest against the selected installed source.
    ///
    /// # Errors
    /// Returns the same binding, record and content failures as the framed service.
    pub fn preview(&self, request: &Request) -> Result<Preview, Failure> {
        execute(&self.binding, request)
    }

    /// Execute one bounded request, preserving the standalone service's typed replies.
    /// # Errors
    /// Returns malformed requests or serialization failures.
    pub fn handle(&self, bytes: &[u8]) -> io::Result<Vec<u8>> {
        if bytes.len() > MAX_REQUEST {
            return Err(io::Error::other("history request exceeds its limit"));
        }
        let request: Envelope = serde_json::from_slice(bytes).map_err(io::Error::other)?;
        let response = Response {
            id: request.id,
            body: execute_body(&self.binding, request.body),
        };
        let mut bytes = serde_json::to_vec(&response).map_err(io::Error::other)?;
        if bytes.len() > MAX_RESPONSE {
            bytes = serde_json::to_vec(&Response {
                id: request.id,
                body: ResponseBody::Native(Box::new(Err(Failure::new(
                    FailureCode::TooLarge,
                    "The complete preview exceeds the native transport limit.",
                )))),
            })
            .map_err(io::Error::other)?;
        }
        Ok(bytes)
    }
}

fn execute(binding: &Binding, request: &Request) -> Result<Preview, Failure> {
    let directory = directory(binding, &request.binding, request.source)?;
    let mut queries = ChainQueries::open(directory)?;
    prepare(&mut queries, &binding.repository, request.source, request)
}

fn read_activity(
    binding: &Binding,
    request: &crate::activity::Request,
) -> Result<crate::activity::Preview, Failure> {
    let directory = directory(binding, &request.binding, request.source)?;
    let mut queries = ChainQueries::open(directory)?;
    crate::activity::prepare(&mut queries, &binding.repository, request.source, request)
}

fn directory<'a>(
    binding: &'a Binding,
    repository: &RepositoryChainBinding,
    source: Source,
) -> Result<&'a PathBuf, Failure> {
    if *repository != binding.repository {
        return Err(Failure::new(
            FailureCode::BindingMismatch,
            "The action belongs to a different repository or chain.",
        ));
    }
    let directory = match source {
        Source::Current => &binding.chain_directory,
        Source::Retained => binding.retained_directory.as_ref().ok_or_else(|| {
            Failure::new(
                FailureCode::Unavailable,
                "A retained input source has not been bound.",
            )
        })?,
    };
    if !directory.is_dir() {
        return Err(Failure::new(
            FailureCode::Unavailable,
            "The bound history source is unavailable.",
        ));
    }
    Ok(directory)
}
