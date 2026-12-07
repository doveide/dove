//! A JSON-RPC connection to one language server.

use std::{
    collections::HashMap,
    future::Future,
    io::{BufReader, Read, Write},
    path::Path,
    sync::{
        Arc, Condvar, Mutex, OnceLock, Weak,
        atomic::{AtomicI64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use lsp_types::{
    ApplyWorkspaceEditParams, ApplyWorkspaceEditResponse, CodeAction, CodeActionContext, CodeActionKind,
    CodeActionParams, CodeActionResponse, CompletionContext, CompletionItem, CompletionParams, CompletionResponse, Diagnostic,
    DidChangeTextDocumentParams, DidCloseTextDocumentParams, DidOpenTextDocumentParams, DidSaveTextDocumentParams,
    DocumentFormattingParams, DocumentRangeFormattingParams, DocumentSymbolParams, DocumentSymbolResponse,
    ExecuteCommandParams, FormattingOptions,
    GotoDefinitionParams, GotoDefinitionResponse, Hover, HoverParams, Location, PartialResultParams, Position,
    PrepareRenameResponse, PublishDiagnosticsParams, Range, ReferenceContext, ReferenceParams, RenameParams,
    ServerCapabilities, SignatureHelp, SignatureHelpContext, SignatureHelpParams, TextDocumentContentChangeEvent,
    TextDocumentIdentifier, TextDocumentItem, TextDocumentPositionParams, TextDocumentSyncCapability,
    TextDocumentSyncKind, TextDocumentSyncSaveOptions, TextEdit, Uri, VersionedTextDocumentIdentifier,
    WorkDoneProgressParams, WorkspaceEdit, WorkspaceSymbolParams, WorkspaceSymbolResponse,
    FileOperationFilter, FileRename, RenameFilesParams,
    notification::{self, Notification},
    request::{self, Request},
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::{
    Error, Event, PositionEncoding, Result,
    transport::{read_message, write_message},
    uri::path_to_uri,
};

/// JSON-RPC's "method not found".
const METHOD_NOT_FOUND: i64 = -32601;

/// What the server said about itself at initialize.
#[derive(Debug)]
pub struct ServerInfo {
    /// The server's own name ("clangd"), or the configured one when it gave none.
    pub name: String,
    /// "clangd version 22.1.8 (…)" as the server reports it, when it does.
    pub version: Option<String>,
    pub capabilities: ServerCapabilities,
    /// What positions count in.
    pub encoding: PositionEncoding,
}

impl ServerInfo {
    /// How the server wants `didChange`: incremental ranges, the whole text,
    /// or not at all.
    pub fn sync_kind(&self) -> TextDocumentSyncKind {
        match &self.capabilities.text_document_sync {
            Some(TextDocumentSyncCapability::Kind(kind)) => *kind,
            Some(TextDocumentSyncCapability::Options(options)) => options.change.unwrap_or(TextDocumentSyncKind::NONE),
            None => TextDocumentSyncKind::NONE,
        }
    }

    /// Whether `didSave` should carry the saved text.
    pub fn save_includes_text(&self) -> bool {
        match &self.capabilities.text_document_sync {
            Some(TextDocumentSyncCapability::Options(options)) => match &options.save {
                Some(TextDocumentSyncSaveOptions::SaveOptions(save)) => save.include_text.unwrap_or(false),
                _ => false,
            },
            _ => false,
        }
    }

    pub fn has_hover(&self) -> bool {
        self.capabilities.hover_provider.as_ref().is_some_and(|hover| match hover {
            lsp_types::HoverProviderCapability::Simple(on) => *on,
            lsp_types::HoverProviderCapability::Options(_) => true,
        })
    }

    pub fn has_definition(&self) -> bool {
        self.capabilities.definition_provider.as_ref().is_some_and(|definition| match definition {
            lsp_types::OneOf::Left(on) => *on,
            lsp_types::OneOf::Right(_) => true,
        })
    }

    pub fn has_references(&self) -> bool {
        self.capabilities.references_provider.as_ref().is_some_and(|references| match references {
            lsp_types::OneOf::Left(on) => *on,
            lsp_types::OneOf::Right(_) => true,
        })
    }

    pub fn has_type_definition(&self) -> bool {
        self.capabilities.type_definition_provider.as_ref().is_some_and(|definition| match definition {
            lsp_types::TypeDefinitionProviderCapability::Simple(on) => *on,
            lsp_types::TypeDefinitionProviderCapability::Options(_) => true,
        })
    }

    pub fn has_implementation(&self) -> bool {
        self.capabilities.implementation_provider.as_ref().is_some_and(|implementation| match implementation {
            lsp_types::ImplementationProviderCapability::Simple(on) => *on,
            lsp_types::ImplementationProviderCapability::Options(_) => true,
        })
    }

    pub fn has_rename(&self) -> bool {
        self.capabilities.rename_provider.as_ref().is_some_and(|rename| match rename {
            lsp_types::OneOf::Left(on) => *on,
            lsp_types::OneOf::Right(_) => true,
        })
    }

    /// Whether `textDocument/prepareRename` says what a rename would rename.
    pub fn prepares_rename(&self) -> bool {
        matches!(
            &self.capabilities.rename_provider,
            Some(lsp_types::OneOf::Right(options)) if options.prepare_provider == Some(true)
        )
    }

    pub fn has_document_symbols(&self) -> bool {
        self.capabilities.document_symbol_provider.as_ref().is_some_and(|symbols| match symbols {
            lsp_types::OneOf::Left(on) => *on,
            lsp_types::OneOf::Right(_) => true,
        })
    }

    pub fn has_workspace_symbols(&self) -> bool {
        self.capabilities.workspace_symbol_provider.as_ref().is_some_and(|symbols| match symbols {
            lsp_types::OneOf::Left(on) => *on,
            lsp_types::OneOf::Right(_) => true,
        })
    }

    pub fn has_formatting(&self) -> bool {
        self.capabilities.document_formatting_provider.as_ref().is_some_and(|formatting| match formatting {
            lsp_types::OneOf::Left(on) => *on,
            lsp_types::OneOf::Right(_) => true,
        })
    }

    /// Whether the server formats a part of a document
    /// (`textDocument/rangeFormatting`), for Format Selection.
    pub fn has_range_formatting(&self) -> bool {
        self.capabilities.document_range_formatting_provider.as_ref().is_some_and(|formatting| match formatting {
            lsp_types::OneOf::Left(on) => *on,
            lsp_types::OneOf::Right(_) => true,
        })
    }

    pub fn has_signature_help(&self) -> bool {
        self.capabilities.signature_help_provider.is_some()
    }

    /// The characters that open signature help (`(`, `,`).
    pub fn signature_triggers(&self) -> &[String] {
        self.capabilities
            .signature_help_provider
            .as_ref()
            .and_then(|signature| signature.trigger_characters.as_deref())
            .unwrap_or_default()
    }

    /// The characters that ask again while signature help shows, besides
    /// the ones that open it.
    pub fn signature_retriggers(&self) -> &[String] {
        self.capabilities
            .signature_help_provider
            .as_ref()
            .and_then(|signature| signature.retrigger_characters.as_deref())
            .unwrap_or_default()
    }

    pub fn has_code_actions(&self) -> bool {
        self.capabilities.code_action_provider.as_ref().is_some_and(|actions| match actions {
            lsp_types::CodeActionProviderCapability::Simple(on) => *on,
            lsp_types::CodeActionProviderCapability::Options(_) => true,
        })
    }

    /// Whether `codeAction/resolve` fills in actions sent without an edit.
    pub fn resolves_code_actions(&self) -> bool {
        matches!(
            &self.capabilities.code_action_provider,
            Some(lsp_types::CodeActionProviderCapability::Options(options)) if options.resolve_provider == Some(true)
        )
    }

    pub fn has_completion(&self) -> bool {
        self.capabilities.completion_provider.is_some()
    }

    /// The characters that open completion by themselves (`.`, `->`'s `>`, `::`'s `:`).
    pub fn completion_triggers(&self) -> &[String] {
        self.capabilities
            .completion_provider
            .as_ref()
            .and_then(|completion| completion.trigger_characters.as_deref())
            .unwrap_or_default()
    }

    /// The commit characters of every completion item that names none
    /// (`allCommitCharacters`).
    pub fn completion_commit_characters(&self) -> Option<&[String]> {
        self.capabilities
            .completion_provider
            .as_ref()
            .and_then(|completion| completion.all_commit_characters.as_deref())
    }

    /// Whether `completionItem/resolve` fills in completion items.
    pub fn resolves_completions(&self) -> bool {
        self.capabilities
            .completion_provider
            .as_ref()
            .is_some_and(|completion| completion.resolve_provider == Some(true))
    }

    /// Which renamed files and folders the server wants to hear about before
    /// they move (`workspace/willRenameFiles`); empty when it doesn't ask.
    pub fn will_rename_filters(&self) -> &[FileOperationFilter] {
        self.capabilities
            .workspace
            .as_ref()
            .and_then(|workspace| workspace.file_operations.as_ref())
            .and_then(|operations| operations.will_rename.as_ref())
            .map_or(&[], |options| options.filters.as_slice())
    }
}

type Reply = Result<Value>;

struct Inner {
    name: String,
    /// Framed message bodies for the writer thread.
    outgoing: mpsc::Sender<Vec<u8>>,
    pending: Mutex<HashMap<i64, smol::channel::Sender<Reply>>>,
    next_id: AtomicI64,
    /// Set (and waited on) when the server's output ends.
    closed: Mutex<bool>,
    closed_changed: Condvar,
    info: OnceLock<Arc<ServerInfo>>,
    root: OnceLock<Uri>,
    /// Work the server reports under way (`$/progress` begin to end), by
    /// token: its title, and the title with the latest message and percentage.
    progress: Mutex<HashMap<String, (String, String)>>,
    /// rust-analyzer's `experimental/serverStatus`: `false` while it loads
    /// the workspace.
    quiescent: Mutex<Option<bool>>,
    /// Its message while its health isn't "ok" ("Flycheck failed …").
    trouble: Mutex<Option<String>>,
    /// The workspace configuration, by section: answers
    /// `workspace/configuration`.
    settings: Mutex<Option<Value>>,
}

/// A connection to a language server. Cheap to clone; every clone talks
/// to the same server.
#[derive(Clone)]
pub struct Client {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client").field("name", &self.inner.name).finish_non_exhaustive()
    }
}

impl Client {
    /// Talk to a server that reads `writer`'s bytes and writes to `reader`.
    /// What it sends unasked (diagnostics, edits to apply) goes to `events`.
    /// Nothing is sent until [`Client::initialize`].
    pub fn new(
        name: impl Into<String>,
        reader: impl Read + Send + 'static,
        writer: impl Write + Send + 'static,
        events: smol::channel::Sender<Event>,
    ) -> Self {
        let name = name.into();
        let (outgoing, queue) = mpsc::channel::<Vec<u8>>();
        let inner = Arc::new(Inner {
            name: name.clone(),
            outgoing,
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicI64::new(1),
            closed: Mutex::new(false),
            closed_changed: Condvar::new(),
            info: OnceLock::new(),
            root: OnceLock::new(),
            progress: Mutex::new(HashMap::new()),
            quiescent: Mutex::new(None),
            trouble: Mutex::new(None),
            settings: Mutex::new(None),
        });

        let writer_name = name.clone();
        let spawned = thread::Builder::new().name(format!("lsp-{name}-write")).spawn(move || {
            let mut writer = writer;
            for body in queue {
                if let Err(err) = write_message(&mut writer, &body) {
                    log::debug!("{writer_name}: write failed: {err}");
                    break;
                }
            }
        });
        if let Err(err) = spawned {
            log::warn!("{name}: could not start the writer thread: {err}");
        }

        let reader_inner = inner.clone();
        let spawned = thread::Builder::new()
            .name(format!("lsp-{name}-read"))
            .spawn(move || reader_inner.read_loop(reader, events));
        if let Err(err) = spawned {
            log::warn!("{name}: could not start the reader thread: {err}");
            inner.close();
        }
        Self { inner }
    }

    pub fn name(&self) -> &str {
        &self.inner.name
    }

    /// What the server said at initialize; `None` before the handshake.
    pub fn info(&self) -> Option<Arc<ServerInfo>> {
        self.inner.info.get().cloned()
    }

    /// Whether the server's output has ended.
    pub fn is_closed(&self) -> bool {
        *self.inner.closed.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    /// What the server says it is busy with (`$/progress`): "Indexing 40%",
    /// "cargo check". Empty when it is idle or doesn't say.
    pub fn progress(&self) -> Vec<String> {
        let progress = self.inner.progress.lock().unwrap_or_else(|poison| poison.into_inner());
        let mut work: Vec<String> = progress.values().map(|(_, text)| text.clone()).collect();
        work.sort();
        work
    }

    /// rust-analyzer's `experimental/serverStatus`: `Some(false)` while it
    /// still loads the workspace (its answers are incomplete until then).
    /// `None` from servers that don't say.
    pub fn quiescent(&self) -> Option<bool> {
        *self.inner.quiescent.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    /// What rust-analyzer says is wrong (`experimental/serverStatus` with a
    /// health other than "ok"): a check that failed to run, a workspace that
    /// didn't load.
    pub fn trouble(&self) -> Option<String> {
        self.inner.trouble.lock().unwrap_or_else(|poison| poison.into_inner()).clone()
    }

    /// Block until the server's output ends, or `timeout` passes (`None`:
    /// no limit). True when it has ended.
    pub fn wait_closed(&self, timeout: Option<Duration>) -> bool {
        let deadline = timeout.map(|timeout| Instant::now() + timeout);
        let mut closed = self.inner.closed.lock().unwrap_or_else(|poison| poison.into_inner());
        while !*closed {
            closed = match deadline {
                None => self
                    .inner
                    .closed_changed
                    .wait(closed)
                    .unwrap_or_else(|poison| poison.into_inner()),
                Some(deadline) => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return false;
                    }
                    self.inner
                        .closed_changed
                        .wait_timeout(closed, left)
                        .unwrap_or_else(|poison| poison.into_inner())
                        .0
                }
            };
        }
        true
    }

    /// Send request `R`. It goes out now; the future resolves with the
    /// answer. Dropping the future first cancels the request.
    pub fn request<R>(&self, params: R::Params) -> impl Future<Output = Result<R::Result>> + Send + 'static + use<R>
    where
        R: Request,
        R::Params: Serialize,
        R::Result: DeserializeOwned + Send + 'static,
    {
        let params = serde_json::to_value(params).map_err(|err| Error::Protocol(format!("{}: {err}", R::METHOD)));
        let reply = self.request_value(R::METHOD, params);
        async move { serde_json::from_value(reply.await?).map_err(|err| Error::Protocol(format!("{}: {err}", R::METHOD))) }
    }

    /// Send request `method` and resolve with the raw answer.
    fn request_value(
        &self,
        method: &'static str,
        params: Result<Value>,
    ) -> impl Future<Output = Result<Value>> + Send + 'static + use<> {
        let sent = params.and_then(|params| self.inner.send_request(method, params));
        async move {
            let (reply, mut guard) = sent?;
            let value = reply.recv().await.map_err(|_| Error::Closed)?;
            guard.armed = false;
            value
        }
    }

    /// Send notification `N`.
    pub fn notify<N>(&self, params: N::Params) -> Result<()>
    where
        N: Notification,
        N::Params: Serialize,
    {
        let params = serde_json::to_value(params).map_err(|err| Error::Protocol(format!("{}: {err}", N::METHOD)))?;
        self.inner.send(json!({ "jsonrpc": "2.0", "method": N::METHOD, "params": params }))
    }

    /// Give the server its workspace configuration: sent now
    /// (`workspace/didChangeConfiguration`) and the answer to its
    /// `workspace/configuration` requests, by section (`json`,
    /// `html.format`).
    pub fn configure(&self, settings: Value) -> Result<()> {
        *self.inner.settings.lock().unwrap_or_else(|poison| poison.into_inner()) = Some(settings.clone());
        self.inner.send(json!({
            "jsonrpc": "2.0",
            "method": notification::DidChangeConfiguration::METHOD,
            "params": { "settings": settings },
        }))
    }

    /// The handshake: `initialize` for the workspace at `root`, then
    /// `initialized` once the server answers.
    pub fn initialize(
        &self,
        root: &Path,
        initialization_options: Option<Value>,
    ) -> impl Future<Output = Result<Arc<ServerInfo>>> + Send + 'static + use<> {
        let root_uri = path_to_uri(root);
        let folder_name = root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| root.to_string_lossy().into_owned());
        let _ = self.inner.root.set(root_uri.clone());
        let params = initialize_params(&root_uri, &folder_name, &root.to_string_lossy(), initialization_options);
        let sent = self.inner.send_request(request::Initialize::METHOD, params);
        let inner = self.inner.clone();
        async move {
            let (reply, mut guard) = sent?;
            let value = reply.recv().await.map_err(|_| Error::Closed)??;
            guard.armed = false;
            let info = Arc::new(server_info(&inner.name, value)?);
            let _ = inner.info.set(info.clone());
            inner.send(json!({ "jsonrpc": "2.0", "method": notification::Initialized::METHOD, "params": {} }))?;
            Ok(info)
        }
    }

    pub fn did_open(&self, uri: Uri, language_id: &str, version: i32, text: String) -> Result<()> {
        self.notify::<notification::DidOpenTextDocument>(DidOpenTextDocumentParams {
            text_document: TextDocumentItem::new(uri, language_id.to_owned(), version, text),
        })
    }

    /// Changes in order, each against the text the previous one left.
    pub fn did_change(&self, uri: Uri, version: i32, changes: Vec<TextDocumentContentChangeEvent>) -> Result<()> {
        self.notify::<notification::DidChangeTextDocument>(DidChangeTextDocumentParams {
            text_document: VersionedTextDocumentIdentifier::new(uri, version),
            content_changes: changes,
        })
    }

    pub fn did_save(&self, uri: Uri, text: Option<String>) -> Result<()> {
        self.notify::<notification::DidSaveTextDocument>(DidSaveTextDocumentParams {
            text_document: TextDocumentIdentifier::new(uri),
            text,
        })
    }

    pub fn did_close(&self, uri: Uri) -> Result<()> {
        self.notify::<notification::DidCloseTextDocument>(DidCloseTextDocumentParams {
            text_document: TextDocumentIdentifier::new(uri),
        })
    }

    pub fn hover(
        &self,
        uri: Uri,
        position: Position,
    ) -> impl Future<Output = Result<Option<Hover>>> + Send + 'static + use<> {
        self.request::<request::HoverRequest>(HoverParams {
            text_document_position_params: TextDocumentPositionParams::new(TextDocumentIdentifier::new(uri), position),
            work_done_progress_params: WorkDoneProgressParams::default(),
        })
    }

    pub fn definition(
        &self,
        uri: Uri,
        position: Position,
    ) -> impl Future<Output = Result<Option<GotoDefinitionResponse>>> + Send + 'static + use<> {
        self.request::<request::GotoDefinition>(GotoDefinitionParams {
            text_document_position_params: TextDocumentPositionParams::new(TextDocumentIdentifier::new(uri), position),
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
        })
    }

    pub fn type_definition(
        &self,
        uri: Uri,
        position: Position,
    ) -> impl Future<Output = Result<Option<GotoDefinitionResponse>>> + Send + 'static + use<> {
        self.request::<request::GotoTypeDefinition>(GotoDefinitionParams {
            text_document_position_params: TextDocumentPositionParams::new(TextDocumentIdentifier::new(uri), position),
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
        })
    }

    pub fn implementation(
        &self,
        uri: Uri,
        position: Position,
    ) -> impl Future<Output = Result<Option<GotoDefinitionResponse>>> + Send + 'static + use<> {
        self.request::<request::GotoImplementation>(GotoDefinitionParams {
            text_document_position_params: TextDocumentPositionParams::new(TextDocumentIdentifier::new(uri), position),
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
        })
    }

    /// `textDocument/prepareRename`: what a rename at `position` would
    /// rename, `None` when nothing there can be.
    pub fn prepare_rename(
        &self,
        uri: Uri,
        position: Position,
    ) -> impl Future<Output = Result<Option<PrepareRenameResponse>>> + Send + 'static + use<> {
        self.request::<request::PrepareRenameRequest>(TextDocumentPositionParams::new(
            TextDocumentIdentifier::new(uri),
            position,
        ))
    }

    /// `textDocument/rename`: the edit that renames the symbol at
    /// `position` everywhere.
    pub fn rename(
        &self,
        uri: Uri,
        position: Position,
        new_name: String,
    ) -> impl Future<Output = Result<Option<WorkspaceEdit>>> + Send + 'static + use<> {
        self.request::<request::Rename>(RenameParams {
            text_document_position: TextDocumentPositionParams::new(TextDocumentIdentifier::new(uri), position),
            new_name,
            work_done_progress_params: WorkDoneProgressParams::default(),
        })
    }

    /// `workspace/willRenameFiles`: the edits that keep the project working
    /// once `files` (and folders) are renamed or moved: imports, `mod`
    /// declarations. Asked before the rename; nothing changes on disk.
    pub fn will_rename_files(
        &self,
        files: Vec<FileRename>,
    ) -> impl Future<Output = Result<Option<WorkspaceEdit>>> + Send + 'static + use<> {
        self.request::<request::WillRenameFiles>(RenameFilesParams { files })
    }

    /// `textDocument/documentSymbol`: a tree of `DocumentSymbol`s, or a
    /// flat list of `SymbolInformation` from servers that send those.
    pub fn document_symbols(
        &self,
        uri: Uri,
    ) -> impl Future<Output = Result<Option<DocumentSymbolResponse>>> + Send + 'static + use<> {
        self.request::<request::DocumentSymbolRequest>(DocumentSymbolParams {
            text_document: TextDocumentIdentifier::new(uri),
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
        })
    }

    /// `workspace/symbol`: the project's symbols matching `query`.
    pub fn workspace_symbols(
        &self,
        query: String,
    ) -> impl Future<Output = Result<Option<WorkspaceSymbolResponse>>> + Send + 'static + use<> {
        self.request::<request::WorkspaceSymbolRequest>(WorkspaceSymbolParams {
            query,
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
        })
    }

    /// `textDocument/formatting`: the edits that format the document, all
    /// against the text as it is now.
    pub fn formatting(
        &self,
        uri: Uri,
        options: FormattingOptions,
    ) -> impl Future<Output = Result<Option<Vec<TextEdit>>>> + Send + 'static + use<> {
        self.request::<request::Formatting>(DocumentFormattingParams {
            text_document: TextDocumentIdentifier::new(uri),
            options,
            work_done_progress_params: WorkDoneProgressParams::default(),
        })
    }

    /// `textDocument/rangeFormatting`: the edits that format `range` of the
    /// document, all against the text as it is now.
    pub fn range_formatting(
        &self,
        uri: Uri,
        range: Range,
        options: FormattingOptions,
    ) -> impl Future<Output = Result<Option<Vec<TextEdit>>>> + Send + 'static + use<> {
        self.request::<request::RangeFormatting>(DocumentRangeFormattingParams {
            text_document: TextDocumentIdentifier::new(uri),
            range,
            options,
            work_done_progress_params: WorkDoneProgressParams::default(),
        })
    }

    /// `textDocument/signatureHelp`: the signatures of the call around
    /// `position`, `None` outside one.
    pub fn signature_help(
        &self,
        uri: Uri,
        position: Position,
        context: Option<SignatureHelpContext>,
    ) -> impl Future<Output = Result<Option<SignatureHelp>>> + Send + 'static + use<> {
        self.request::<request::SignatureHelpRequest>(SignatureHelpParams {
            context,
            text_document_position_params: TextDocumentPositionParams::new(TextDocumentIdentifier::new(uri), position),
            work_done_progress_params: WorkDoneProgressParams::default(),
        })
    }

    /// `textDocument/references`, the declaration included.
    pub fn references(
        &self,
        uri: Uri,
        position: Position,
    ) -> impl Future<Output = Result<Option<Vec<Location>>>> + Send + 'static + use<> {
        self.request::<request::References>(ReferenceParams {
            text_document_position: TextDocumentPositionParams::new(TextDocumentIdentifier::new(uri), position),
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
            context: ReferenceContext {
                include_declaration: true,
            },
        })
    }

    /// `textDocument/completion`. A list's `itemDefaults` (which lsp-types
    /// does not model) are copied into its items.
    pub fn completion(
        &self,
        uri: Uri,
        position: Position,
        context: Option<CompletionContext>,
    ) -> impl Future<Output = Result<Option<CompletionResponse>>> + Send + 'static + use<> {
        let method = request::Completion::METHOD;
        let params = serde_json::to_value(CompletionParams {
            text_document_position: TextDocumentPositionParams::new(TextDocumentIdentifier::new(uri), position),
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
            context,
        })
        .map_err(|err| Error::Protocol(format!("{method}: {err}")));
        let reply = self.request_value(method, params);
        async move {
            let mut value = reply.await?;
            expand_item_defaults(&mut value);
            serde_json::from_value(value).map_err(|err| Error::Protocol(format!("{method}: {err}")))
        }
    }

    /// `completionItem/resolve`: fill in an item's documentation, detail
    /// and additional edits.
    pub fn completion_resolve(
        &self,
        item: CompletionItem,
    ) -> impl Future<Output = Result<CompletionItem>> + Send + 'static + use<> {
        self.request::<request::ResolveCompletionItem>(item)
    }

    /// The fixes and refactorings for `range`, given the diagnostics there.
    pub fn code_actions(
        &self,
        uri: Uri,
        range: Range,
        diagnostics: Vec<Diagnostic>,
        only: Option<Vec<CodeActionKind>>,
    ) -> impl Future<Output = Result<Option<CodeActionResponse>>> + Send + 'static + use<> {
        self.request::<request::CodeActionRequest>(CodeActionParams {
            text_document: TextDocumentIdentifier::new(uri),
            range,
            context: CodeActionContext {
                diagnostics,
                only,
                trigger_kind: None,
            },
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
        })
    }

    /// `codeAction/resolve`: fill in an action's edit.
    pub fn resolve_code_action(
        &self,
        action: CodeAction,
    ) -> impl Future<Output = Result<CodeAction>> + Send + 'static + use<> {
        self.request::<request::CodeActionResolveRequest>(action)
    }

    /// `workspace/executeCommand`; the server usually answers by sending
    /// `workspace/applyEdit` first.
    pub fn execute_command(
        &self,
        command: String,
        arguments: Vec<Value>,
    ) -> impl Future<Output = Result<Option<Value>>> + Send + 'static + use<> {
        self.request::<request::ExecuteCommand>(ExecuteCommandParams {
            command,
            arguments,
            work_done_progress_params: WorkDoneProgressParams::default(),
        })
    }

    /// `shutdown`, then `exit` once the server agrees. The server closes
    /// its output after `exit`.
    pub fn shutdown(&self) -> impl Future<Output = Result<()>> + Send + 'static + use<> {
        let answer = self.request::<request::Shutdown>(());
        let client = self.clone();
        async move {
            let answered = answer.await;
            let exited = client.notify::<notification::Exit>(());
            answered.and(exited)
        }
    }
}

/// Cancels a request whose future was dropped before the answer came.
struct CancelGuard {
    inner: Weak<Inner>,
    id: i64,
    armed: bool,
}

impl Drop for CancelGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if let Some(inner) = self.inner.upgrade() {
            let removed = inner.lock_pending().remove(&self.id).is_some();
            if removed {
                let _ = inner.send(json!({
                    "jsonrpc": "2.0",
                    "method": notification::Cancel::METHOD,
                    "params": { "id": self.id },
                }));
            }
        }
    }
}

impl Inner {
    fn lock_pending(&self) -> std::sync::MutexGuard<'_, HashMap<i64, smol::channel::Sender<Reply>>> {
        self.pending.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    fn is_closed(&self) -> bool {
        *self.closed.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    fn send(&self, message: Value) -> Result<()> {
        if self.is_closed() {
            return Err(Error::Closed);
        }
        let body = serde_json::to_vec(&message).map_err(|err| Error::Protocol(err.to_string()))?;
        self.outgoing.send(body).map_err(|_| Error::Closed)
    }

    fn send_request(
        self: &Arc<Self>,
        method: &'static str,
        params: Value,
    ) -> Result<(smol::channel::Receiver<Reply>, CancelGuard)> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (reply, answer) = smol::channel::bounded(1);
        // Registered before sending, so an answer that comes back at once
        // finds its request.
        self.lock_pending().insert(id, reply);
        let guard = CancelGuard {
            inner: Arc::downgrade(self),
            id,
            armed: true,
        };
        if let Err(err) = self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })) {
            self.lock_pending().remove(&id);
            return Err(err);
        }
        Ok((answer, guard))
    }

    fn read_loop(self: Arc<Self>, reader: impl Read, events: smol::channel::Sender<Event>) {
        let mut reader = BufReader::new(reader);
        loop {
            let body = match read_message(&mut reader) {
                Ok(Some(body)) => body,
                Ok(None) => break,
                Err(err) => {
                    log::debug!("{}: read failed: {err}", self.name);
                    break;
                }
            };
            match serde_json::from_slice::<Value>(&body) {
                Ok(message) => self.dispatch(message, &events),
                Err(err) => log::warn!("{}: not JSON: {err}", self.name),
            }
        }
        self.close();
    }

    /// The server's output ended: fail what is still waiting.
    fn close(&self) {
        {
            let mut closed = self.closed.lock().unwrap_or_else(|poison| poison.into_inner());
            *closed = true;
        }
        self.closed_changed.notify_all();
        for (_, reply) in self.lock_pending().drain() {
            let _ = reply.try_send(Err(Error::Closed));
        }
    }

    fn dispatch(&self, mut message: Value, events: &smol::channel::Sender<Event>) {
        let method = message.get("method").and_then(Value::as_str).map(str::to_owned);
        let id = message.get_mut("id").map(Value::take);
        let params = message.get_mut("params").map(Value::take).unwrap_or(Value::Null);
        match (method, id) {
            (None, Some(id)) => self.response(id, message),
            (Some(method), Some(id)) => self.server_request(&method, id, params, events),
            (Some(method), None) => self.notification(&method, params, events),
            (None, None) => log::warn!("{}: message with neither id nor method", self.name),
        }
    }

    fn response(&self, id: Value, mut message: Value) {
        let Some(id) = id.as_i64() else {
            log::warn!("{}: answer to unknown request {id}", self.name);
            return;
        };
        // Cancelled requests are answered too; nobody waits for those.
        let Some(reply) = self.lock_pending().remove(&id) else {
            return;
        };
        let answer = match message.get_mut("error") {
            Some(error) => Err(Error::Server {
                code: error.get("code").and_then(Value::as_i64).unwrap_or_default(),
                message: error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown error")
                    .to_owned(),
            }),
            None => Ok(message.get_mut("result").map(Value::take).unwrap_or(Value::Null)),
        };
        let _ = reply.try_send(answer);
    }

    fn respond(&self, id: Value, result: Value) {
        let _ = self.send(json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    }

    fn server_request(&self, method: &str, id: Value, params: Value, events: &smol::channel::Sender<Event>) {
        match method {
            request::ApplyWorkspaceEdit::METHOD => match serde_json::from_value::<ApplyWorkspaceEditParams>(params) {
                Ok(params) => {
                    let request = ApplyEditRequest {
                        label: params.label,
                        edit: params.edit,
                        responder: Some(Responder {
                            id,
                            outgoing: self.outgoing.clone(),
                        }),
                    };
                    // A closed channel drops the request, which answers "not applied".
                    let _ = events.try_send(Event::ApplyEdit(request));
                }
                Err(err) => self.respond(
                    id,
                    json!({ "applied": false, "failureReason": format!("bad workspace/applyEdit: {err}") }),
                ),
            },
            request::WorkspaceConfiguration::METHOD => {
                let settings = self.settings.lock().unwrap_or_else(|poison| poison.into_inner());
                let answers: Vec<Value> = params
                    .get("items")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .map(|item| {
                                let section = item.get("section").and_then(Value::as_str);
                                settings.as_ref().and_then(|settings| setting(settings, section)).unwrap_or(Value::Null)
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                drop(settings);
                self.respond(id, Value::Array(answers));
            }
            request::WorkspaceFoldersRequest::METHOD => {
                let folders = self.root.get().map(|root| {
                    let name = crate::uri::uri_to_path(root)
                        .and_then(|path| path.file_name().map(|name| name.to_string_lossy().into_owned()))
                        .unwrap_or_default();
                    json!([{ "uri": root, "name": name }])
                });
                self.respond(id, folders.unwrap_or(Value::Null));
            }
            request::ShowDocument::METHOD => self.respond(id, json!({ "success": false })),
            request::WorkDoneProgressCreate::METHOD
            | request::RegisterCapability::METHOD
            | request::UnregisterCapability::METHOD
            | request::ShowMessageRequest::METHOD
            | request::SemanticTokensRefresh::METHOD
            | request::InlayHintRefreshRequest::METHOD
            | request::CodeLensRefresh::METHOD
            | request::WorkspaceDiagnosticRefresh::METHOD => self.respond(id, Value::Null),
            _ => {
                let _ = self.send(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": METHOD_NOT_FOUND, "message": format!("dove does not handle {method}") },
                }));
            }
        }
    }

    fn notification(&self, method: &str, params: Value, events: &smol::channel::Sender<Event>) {
        match method {
            notification::PublishDiagnostics::METHOD => match serde_json::from_value::<PublishDiagnosticsParams>(params) {
                Ok(params) => {
                    let _ = events.try_send(Event::Diagnostics(params));
                }
                Err(err) => log::warn!("{}: bad publishDiagnostics: {err}", self.name),
            },
            notification::LogMessage::METHOD | notification::ShowMessage::METHOD => {
                let text = params.get("message").and_then(Value::as_str).unwrap_or_default();
                log::debug!("{}: {text}", self.name);
            }
            notification::Progress::METHOD => self.progressed(&params),
            "experimental/serverStatus" => {
                let quiescent = params.get("quiescent").and_then(Value::as_bool);
                *self.quiescent.lock().unwrap_or_else(|poison| poison.into_inner()) = quiescent;
                let healthy = params.get("health").and_then(Value::as_str).is_none_or(|health| health == "ok");
                let message = params.get("message").and_then(Value::as_str).map(str::trim).filter(|message| !message.is_empty());
                *self.trouble.lock().unwrap_or_else(|poison| poison.into_inner()) =
                    message.filter(|_| !healthy).map(str::to_owned);
            }
            // Telemetry and server extensions (clangd's file status).
            _ => {}
        }
    }

    /// `$/progress`: work begins, reports how far it got, or ends.
    fn progressed(&self, params: &Value) {
        let Some(token) = params.get("token").map(|token| match token {
            Value::String(token) => token.clone(),
            other => other.to_string(),
        }) else {
            return;
        };
        let value = params.get("value").unwrap_or(&Value::Null);
        let mut progress = self.progress.lock().unwrap_or_else(|poison| poison.into_inner());
        let describe = |title: &str| {
            let mut text = title.to_owned();
            if let Some(message) = value.get("message").and_then(Value::as_str).filter(|message| !message.is_empty()) {
                text.push_str(": ");
                text.push_str(message);
            }
            if let Some(percentage) = value.get("percentage").and_then(Value::as_u64) {
                text.push_str(&format!(" {percentage}%"));
            }
            text
        };
        match value.get("kind").and_then(Value::as_str) {
            Some("begin") => {
                let title = value.get("title").and_then(Value::as_str).unwrap_or("working").to_owned();
                let text = describe(&title);
                progress.insert(token, (title, text));
            }
            Some("report") => {
                if let Some((title, text)) = progress.get_mut(&token) {
                    *text = describe(title);
                }
            }
            Some("end") => {
                progress.remove(&token);
            }
            _ => {}
        }
    }
}

/// Answers one `workspace/applyEdit`.
struct Responder {
    id: Value,
    outgoing: mpsc::Sender<Vec<u8>>,
}

/// A server asking the editor to change documents (a code action's
/// command, a rename). Answer with [`ApplyEditRequest::respond`]; dropping
/// it unanswered tells the server the edit was not applied.
pub struct ApplyEditRequest {
    /// What the edit is for, to show in undo history.
    pub label: Option<String>,
    pub edit: WorkspaceEdit,
    responder: Option<Responder>,
}

impl std::fmt::Debug for ApplyEditRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApplyEditRequest")
            .field("label", &self.label)
            .field("edit", &self.edit)
            .finish_non_exhaustive()
    }
}

impl ApplyEditRequest {
    /// Tell the server whether the edit was applied (and if not, why).
    pub fn respond(mut self, applied: bool, failure_reason: Option<String>) {
        self.answer(applied, failure_reason);
    }

    fn answer(&mut self, applied: bool, failure_reason: Option<String>) {
        let Some(responder) = self.responder.take() else {
            return;
        };
        let result = ApplyWorkspaceEditResponse {
            applied,
            failure_reason,
            failed_change: None,
        };
        let message = json!({ "jsonrpc": "2.0", "id": responder.id, "result": result });
        if let Ok(body) = serde_json::to_vec(&message) {
            let _ = responder.outgoing.send(body);
        }
    }
}

impl Drop for ApplyEditRequest {
    fn drop(&mut self) {
        self.answer(false, Some("dove did not apply the edit".to_owned()));
    }
}

/// The part of `settings` a `workspace/configuration` item asks for: all of
/// it without a section, else the dotted path (`html.format`).
fn setting(settings: &Value, section: Option<&str>) -> Option<Value> {
    let Some(section) = section.filter(|section| !section.is_empty()) else {
        return Some(settings.clone());
    };
    if let Some(value) = settings.get(section) {
        return Some(value.clone());
    }
    section.split('.').try_fold(settings, |value, key| value.get(key)).cloned()
}

/// What dove can do, as `initialize` tells the server.
fn initialize_params(root_uri: &Uri, folder_name: &str, root_path: &str, options: Option<Value>) -> Value {
    let encodings = ["utf-8", "utf-32", "utf-16"];
    let mut params = json!({
        "processId": std::process::id(),
        "clientInfo": { "name": "dove", "version": env!("CARGO_PKG_VERSION") },
        "rootPath": root_path,
        "rootUri": root_uri,
        "workspaceFolders": [{ "uri": root_uri, "name": folder_name }],
        "capabilities": {
            "general": {
                "positionEncodings": encodings,
                "markdown": { "parser": "dove" },
            },
            "workspace": {
                "applyEdit": true,
                "workspaceEdit": {
                    "documentChanges": true,
                    "resourceOperations": ["create", "rename", "delete"],
                    "failureHandling": "abort",
                },
                "workspaceFolders": true,
                "symbol": {
                    "dynamicRegistration": false,
                    "symbolKind": { "valueSet": (1..=26).collect::<Vec<u32>>() },
                },
                "configuration": true,
                "didChangeConfiguration": { "dynamicRegistration": false },
                "executeCommand": { "dynamicRegistration": false },
                // Imports follow a file the tree renames or moves.
                "fileOperations": { "dynamicRegistration": false, "willRename": true },
            },
            "textDocument": {
                "synchronization": {
                    "dynamicRegistration": false,
                    "didSave": true,
                    "willSave": false,
                    "willSaveWaitUntil": false,
                },
                "publishDiagnostics": {
                    "relatedInformation": true,
                    "codeDescriptionSupport": true,
                    "dataSupport": true,
                    "versionSupport": true,
                    "tagSupport": { "valueSet": [1, 2] },
                },
                "hover": { "contentFormat": ["markdown", "plaintext"] },
                "definition": { "linkSupport": true },
                "typeDefinition": { "linkSupport": true },
                "implementation": { "linkSupport": true },
                "references": { "dynamicRegistration": false },
                // Symbols as a tree, each with the range of its name.
                "documentSymbol": {
                    "hierarchicalDocumentSymbolSupport": true,
                    "symbolKind": { "valueSet": (1..=26).collect::<Vec<u32>>() },
                },
                "rename": {
                    "dynamicRegistration": false,
                    "prepareSupport": true,
                    // Identifier (1): a server may leave the range to the editor.
                    "prepareSupportDefaultBehavior": 1,
                },
                "formatting": { "dynamicRegistration": false },
                "rangeFormatting": { "dynamicRegistration": false },
                "signatureHelp": {
                    "signatureInformation": {
                        "documentationFormat": ["markdown", "plaintext"],
                        "parameterInformation": { "labelOffsetSupport": true },
                        "activeParameterSupport": true,
                    },
                    "contextSupport": true,
                },
                "completion": {
                    "completionItem": {
                        "snippetSupport": true,
                        "commitCharactersSupport": true,
                        "documentationFormat": ["markdown", "plaintext"],
                        "deprecatedSupport": true,
                        "preselectSupport": true,
                        "tagSupport": { "valueSet": [1] },
                        "insertReplaceSupport": true,
                        "resolveSupport": { "properties": ["documentation", "detail", "additionalTextEdits"] },
                        // asIs (1) and adjustIndentation (2).
                        "insertTextModeSupport": { "valueSet": [1, 2] },
                        "labelDetailsSupport": true,
                    },
                    "completionItemKind": { "valueSet": (1..=25).collect::<Vec<u32>>() },
                    // Expanded into the items as they arrive (`expand_item_defaults`).
                    "completionList": {
                        "itemDefaults": ["commitCharacters", "editRange", "insertTextFormat", "insertTextMode", "data"],
                    },
                    // The editor indents an item's continuation lines like the
                    // line it lands on unless the item says asIs.
                    "insertTextMode": 2,
                    "contextSupport": true,
                },
                "codeAction": {
                    "codeActionLiteralSupport": {
                        "codeActionKind": {
                            "valueSet": [
                                "", "quickfix", "refactor", "refactor.extract", "refactor.inline",
                                "refactor.rewrite", "source", "source.organizeImports", "source.fixAll",
                            ],
                        },
                    },
                    "isPreferredSupport": true,
                    "disabledSupport": true,
                    "dataSupport": true,
                    "resolveSupport": { "properties": ["edit"] },
                },
            },
            "window": { "workDoneProgress": true, "showDocument": { "support": false } },
            // rust-analyzer says when it has loaded the workspace.
            "experimental": { "serverStatusNotification": true },
            // clangd before LSP 3.17's positionEncodings.
            "offsetEncoding": encodings,
        },
    });
    if let Some(options) = options {
        params["initializationOptions"] = options;
    }
    params
}

fn server_info(configured_name: &str, mut result: Value) -> Result<ServerInfo> {
    let capabilities: ServerCapabilities = serde_json::from_value(
        result.get_mut("capabilities").map(Value::take).unwrap_or_else(|| json!({})),
    )
    .map_err(|err| Error::Protocol(format!("initialize: {err}")))?;
    let announced = capabilities
        .position_encoding
        .clone()
        .or_else(|| {
            result
                .get("offsetEncoding")
                .and_then(Value::as_str)
                .map(|kind| kind.to_owned().into())
        });
    let server = result.get("serverInfo");
    let name = server
        .and_then(|server| server.get("name"))
        .and_then(Value::as_str)
        .unwrap_or(configured_name)
        .to_owned();
    let version = server
        .and_then(|server| server.get("version"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    Ok(ServerInfo {
        name,
        version,
        capabilities,
        encoding: PositionEncoding::from_kind(announced.as_ref()),
    })
}

/// Copy a completion list's LSP 3.17 `itemDefaults` (which lsp-types does
/// not model) into the items that lack the field, the way VS Code reads
/// them: `editRange` becomes the item's `textEdit`, with its `textEditText`
/// (else its label) as the text.
fn expand_item_defaults(list: &mut Value) {
    let Some(defaults) = list.as_object_mut().and_then(|list| list.remove("itemDefaults")) else {
        return;
    };
    let Some(items) = list.get_mut("items").and_then(Value::as_array_mut) else {
        return;
    };
    for item in items.iter_mut().filter_map(Value::as_object_mut) {
        for field in ["commitCharacters", "insertTextFormat", "insertTextMode", "data"] {
            if let Some(value) = defaults.get(field)
                && !item.contains_key(field)
            {
                item.insert(field.to_owned(), value.clone());
            }
        }
        if let Some(range) = defaults.get("editRange")
            && !item.contains_key("textEdit")
        {
            let text = item.get("textEditText").or_else(|| item.get("label")).cloned().unwrap_or_default();
            let edit = match (range.get("insert"), range.get("replace")) {
                (Some(insert), Some(replace)) => json!({ "newText": text, "insert": insert, "replace": replace }),
                _ => json!({ "newText": text, "range": range }),
            };
            item.insert("textEdit".to_owned(), edit);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{Peer, connect};
    use lsp_types::{DiagnosticSeverity, HoverContents, MarkupContent, MarkupKind};
    use smol::block_on;

    fn initialized(capabilities: Value) -> (Client, Peer, smol::channel::Receiver<Event>) {
        let (client, mut server, events) = connect("clangd");
        let init = client.initialize(Path::new(env!("CARGO_MANIFEST_DIR")), Some(json!({ "fallbackFlags": [] })));
        let request = server.recv();
        assert_eq!(request["method"], "initialize");
        server.respond(
            &request,
            json!({
                "capabilities": capabilities,
                "serverInfo": { "name": "clangd", "version": "clangd version 22.1.8" },
            }),
        );
        block_on(init).unwrap();
        assert_eq!(server.recv()["method"], "initialized");
        (client, server, events)
    }

    #[test]
    fn handshake() {
        let (client, mut server, _events) = connect("clangd");
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let init = client.initialize(root, Some(json!({ "fallbackFlags": ["-std=c++20"] })));
        let request = server.recv();
        assert_eq!(request["method"], "initialize");
        let params = &request["params"];
        assert_eq!(params["rootUri"], path_to_uri(root).as_str());
        assert_eq!(params["processId"], std::process::id());
        assert_eq!(params["initializationOptions"]["fallbackFlags"][0], "-std=c++20");
        assert_eq!(params["capabilities"]["general"]["positionEncodings"][0], "utf-8");
        assert_eq!(params["capabilities"]["workspace"]["applyEdit"], true);
        assert_eq!(
            params["capabilities"]["textDocument"]["codeAction"]["resolveSupport"]["properties"][0],
            "edit"
        );
        assert_eq!(params["capabilities"]["experimental"]["serverStatusNotification"], true);
        server.respond(
            &request,
            json!({
                "capabilities": {
                    "positionEncoding": "utf-8",
                    "textDocumentSync": { "openClose": true, "change": 2, "save": { "includeText": false } },
                    "hoverProvider": true,
                    "definitionProvider": true,
                    "codeActionProvider": { "codeActionKinds": ["quickfix"], "resolveProvider": true },
                    "completionProvider": { "triggerCharacters": [".", ">", ":"] },
                },
                "serverInfo": { "name": "clangd", "version": "clangd version 22.1.8" },
            }),
        );
        let info = block_on(init).unwrap();
        assert_eq!(info.name, "clangd");
        assert_eq!(info.version.as_deref(), Some("clangd version 22.1.8"));
        assert_eq!(info.encoding, PositionEncoding::Utf8);
        assert_eq!(info.sync_kind(), TextDocumentSyncKind::INCREMENTAL);
        assert!(!info.save_includes_text());
        assert!(info.has_hover() && info.has_definition() && info.has_code_actions() && info.has_completion());
        assert!(info.resolves_code_actions());
        assert_eq!(info.completion_triggers(), [".", ">", ":"]);
        assert!(client.info().is_some());
        let initialized = server.recv();
        assert_eq!(initialized["method"], "initialized");
        assert!(initialized.get("id").is_none());
    }

    #[test]
    fn legacy_offset_encoding_and_defaults() {
        let (client, mut server, _events) = connect("old");
        let init = client.initialize(Path::new("/"), None);
        let request = server.recv();
        assert!(request["params"].get("initializationOptions").is_none());
        server.respond(&request, json!({ "capabilities": { "textDocumentSync": 1 }, "offsetEncoding": "utf-32" }));
        let info = block_on(init).unwrap();
        assert_eq!(info.name, "old");
        assert_eq!(info.encoding, PositionEncoding::Utf32);
        assert_eq!(info.sync_kind(), TextDocumentSyncKind::FULL);
        assert!(!info.has_hover() && !info.has_code_actions());
    }

    #[test]
    fn document_sync() {
        let (client, mut server, _events) = initialized(json!({}));
        let uri = path_to_uri(Path::new(env!("CARGO_MANIFEST_DIR")).join("queue.cpp").as_path());
        client.did_open(uri.clone(), "cpp", 1, "int x;\n".into()).unwrap();
        client
            .did_change(
                uri.clone(),
                2,
                vec![
                    TextDocumentContentChangeEvent {
                        range: Some(Range::new(Position::new(0, 4), Position::new(0, 5))),
                        range_length: None,
                        text: "y".into(),
                    },
                    TextDocumentContentChangeEvent {
                        range: Some(Range::new(Position::new(1, 0), Position::new(1, 0))),
                        range_length: None,
                        text: "int z;\n".into(),
                    },
                ],
            )
            .unwrap();
        client.did_save(uri.clone(), None).unwrap();
        client.did_close(uri.clone()).unwrap();

        let open = server.recv();
        assert_eq!(open["method"], "textDocument/didOpen");
        assert_eq!(open["params"]["textDocument"]["uri"], uri.as_str());
        assert_eq!(open["params"]["textDocument"]["languageId"], "cpp");
        assert_eq!(open["params"]["textDocument"]["version"], 1);
        assert_eq!(open["params"]["textDocument"]["text"], "int x;\n");
        let change = server.recv();
        assert_eq!(change["method"], "textDocument/didChange");
        assert_eq!(change["params"]["textDocument"]["version"], 2);
        let changes = change["params"]["contentChanges"].as_array().unwrap();
        assert_eq!(changes.len(), 2);
        assert_eq!(changes[0]["range"]["start"], json!({ "line": 0, "character": 4 }));
        assert_eq!(changes[0]["text"], "y");
        assert_eq!(changes[1]["text"], "int z;\n");
        let save = server.recv();
        assert_eq!(save["method"], "textDocument/didSave");
        assert!(save["params"].get("text").is_none());
        assert_eq!(server.recv()["method"], "textDocument/didClose");
    }

    #[test]
    fn diagnostics_arrive_as_events() {
        let (_client, mut server, events) = initialized(json!({}));
        let uri = path_to_uri(Path::new(env!("CARGO_MANIFEST_DIR")).join("queue.cpp").as_path());
        server.notify(
            "textDocument/publishDiagnostics",
            json!({
                "uri": uri,
                "version": 3,
                "diagnostics": [{
                    "range": { "start": { "line": 12, "character": 8 }, "end": { "line": 12, "character": 13 } },
                    "severity": 1,
                    "source": "clang",
                    "code": "ovl_no_viable_member_function_in_call",
                    "message": "No matching member function for call to 'flush'",
                }],
            }),
        );
        server.notify("window/logMessage", json!({ "type": 3, "message": "indexing" }));
        match events.recv_blocking().unwrap() {
            Event::Diagnostics(params) => {
                assert_eq!(params.uri, uri);
                assert_eq!(params.version, Some(3));
                assert_eq!(params.diagnostics.len(), 1);
                assert_eq!(params.diagnostics[0].severity, Some(DiagnosticSeverity::ERROR));
                assert_eq!(params.diagnostics[0].range.start, Position::new(12, 8));
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn progress_and_server_status_are_tracked() {
        let (client, mut server, events) = initialized(json!({}));
        let uri = path_to_uri(Path::new("/a.rs"));
        // A publish after the notifications says they were read.
        let flush = |server: &mut Peer| {
            server.notify("textDocument/publishDiagnostics", json!({ "uri": uri, "diagnostics": [] }));
            assert!(matches!(events.recv_blocking().unwrap(), Event::Diagnostics(_)));
        };
        assert_eq!(client.quiescent(), None);
        server.notify("experimental/serverStatus", json!({ "health": "ok", "quiescent": false }));
        server.notify("$/progress", json!({ "token": "rustAnalyzer/Indexing", "value": { "kind": "begin", "title": "Indexing", "percentage": 0 } }));
        server.notify("$/progress", json!({ "token": 7, "value": { "kind": "begin", "title": "cargo check" } }));
        server.notify("$/progress", json!({ "token": "rustAnalyzer/Indexing", "value": { "kind": "report", "message": "3/9 (core)", "percentage": 33 } }));
        flush(&mut server);
        assert_eq!(client.quiescent(), Some(false));
        assert_eq!(client.progress(), ["Indexing: 3/9 (core) 33%", "cargo check"]);
        server.notify("$/progress", json!({ "token": 7, "value": { "kind": "end" } }));
        server.notify("experimental/serverStatus", json!({ "health": "warning", "quiescent": true, "message": "Flycheck failed to run" }));
        flush(&mut server);
        assert_eq!(client.quiescent(), Some(true));
        assert_eq!(client.trouble().as_deref(), Some("Flycheck failed to run"));
        assert_eq!(client.progress(), ["Indexing: 3/9 (core) 33%"]);
        server.notify("experimental/serverStatus", json!({ "health": "ok", "quiescent": true }));
        flush(&mut server);
        assert_eq!(client.trouble(), None);
    }

    #[test]
    fn requests_resolve_out_of_order() {
        let (client, mut server, _events) = initialized(json!({ "hoverProvider": true }));
        let uri = path_to_uri(Path::new(env!("CARGO_MANIFEST_DIR")).join("a.rs").as_path());
        let hover = client.hover(uri.clone(), Position::new(1, 2));
        let definition = client.definition(uri.clone(), Position::new(3, 4));
        let hover_request = server.recv();
        let definition_request = server.recv();
        assert_eq!(hover_request["method"], "textDocument/hover");
        assert_eq!(hover_request["params"]["position"], json!({ "line": 1, "character": 2 }));
        assert_eq!(definition_request["method"], "textDocument/definition");
        server.respond(
            &definition_request,
            json!([{
                "targetUri": uri,
                "targetRange": { "start": { "line": 9, "character": 0 }, "end": { "line": 9, "character": 5 } },
                "targetSelectionRange": { "start": { "line": 9, "character": 0 }, "end": { "line": 9, "character": 5 } },
            }]),
        );
        server.respond(&hover_request, json!({ "contents": { "kind": "markdown", "value": "`int x`" } }));
        match block_on(definition).unwrap() {
            Some(GotoDefinitionResponse::Link(links)) => assert_eq!(links[0].target_range.start.line, 9),
            other => panic!("unexpected {other:?}"),
        }
        let hover = block_on(hover).unwrap().unwrap();
        assert_eq!(
            hover.contents,
            HoverContents::Markup(MarkupContent {
                kind: MarkupKind::Markdown,
                value: "`int x`".into(),
            })
        );
    }

    #[test]
    fn code_actions_and_resolve() {
        let (client, mut server, _events) = initialized(json!({ "codeActionProvider": { "resolveProvider": true } }));
        let uri = path_to_uri(Path::new(env!("CARGO_MANIFEST_DIR")).join("queue.cpp").as_path());
        let range = Range::new(Position::new(12, 8), Position::new(12, 13));
        let diagnostic = Diagnostic::new_simple(range, "no matching member function for call to 'flush'".into());
        let actions = client.code_actions(uri.clone(), range, vec![diagnostic], Some(vec![CodeActionKind::QUICKFIX]));
        let request = server.recv();
        assert_eq!(request["method"], "textDocument/codeAction");
        assert_eq!(request["params"]["context"]["diagnostics"][0]["range"]["start"]["character"], 8);
        assert_eq!(request["params"]["context"]["only"][0], "quickfix");
        server.respond(
            &request,
            json!([
                { "title": "change 'flush' to 'flush_locked'", "kind": "quickfix", "isPreferred": true, "data": { "n": 1 } },
                { "title": "Apply fix", "command": "clangd.applyFix", "arguments": [] },
            ]),
        );
        let actions = block_on(actions).unwrap().unwrap();
        assert_eq!(actions.len(), 2);
        let lsp_types::CodeActionOrCommand::CodeAction(action) = actions[0].clone() else {
            panic!("expected a code action");
        };
        assert_eq!(action.is_preferred, Some(true));

        let resolved = client.resolve_code_action(action);
        let request = server.recv();
        assert_eq!(request["method"], "codeAction/resolve");
        assert_eq!(request["params"]["data"]["n"], 1);
        server.respond(
            &request,
            json!({
                "title": "change 'flush' to 'flush_locked'",
                "edit": { "changes": { uri.as_str(): [{
                    "range": { "start": { "line": 12, "character": 8 }, "end": { "line": 12, "character": 13 } },
                    "newText": "flush_locked",
                }] } },
            }),
        );
        let resolved = block_on(resolved).unwrap();
        let edits = &resolved.edit.unwrap().changes.unwrap()[&uri];
        assert_eq!(edits[0].new_text, "flush_locked");

        let command = client.execute_command("clangd.applyFix".into(), vec![json!({ "x": 1 })]);
        let request = server.recv();
        assert_eq!(request["method"], "workspace/executeCommand");
        assert_eq!(request["params"]["arguments"][0]["x"], 1);
        server.respond(&request, Value::Null);
        assert_eq!(block_on(command).unwrap(), None);
    }

    #[test]
    fn completion_expands_item_defaults_and_resolves() {
        let (client, mut server, _events) = initialized(
            json!({ "completionProvider": { "resolveProvider": true, "allCommitCharacters": [".", "("] } }),
        );
        assert!(client.info().unwrap().resolves_completions());
        assert_eq!(client.info().unwrap().completion_commit_characters(), Some(&[".".to_owned(), "(".to_owned()][..]));
        let uri = path_to_uri(Path::new(env!("CARGO_MANIFEST_DIR")).join("main.rs").as_path());
        let completion = client.completion(uri, Position::new(3, 6), None);
        let request = server.recv();
        assert_eq!(request["method"], "textDocument/completion");
        let range = json!({ "start": { "line": 3, "character": 4 }, "end": { "line": 3, "character": 6 } });
        server.respond(
            &request,
            json!({
                "isIncomplete": true,
                "itemDefaults": {
                    "editRange": range,
                    "commitCharacters": ["."],
                    "insertTextFormat": 2,
                    "insertTextMode": 2,
                    "data": { "file": 7 },
                },
                "items": [
                    { "label": "push", "textEditText": "push(${1:value})" },
                    { "label": "pop", "commitCharacters": [], "insertTextFormat": 1, "data": 1 },
                    { "label": "len", "textEdit": { "newText": "len()", "range": range } },
                ],
            }),
        );
        let Some(CompletionResponse::List(list)) = block_on(completion).unwrap() else {
            panic!("expected a list");
        };
        assert!(list.is_incomplete);
        let [push, pop, len] = &list.items[..] else {
            panic!("expected three items");
        };
        let lsp_types::CompletionTextEdit::Edit(edit) = push.text_edit.as_ref().unwrap() else {
            panic!("expected a plain edit");
        };
        assert_eq!(edit.new_text, "push(${1:value})");
        assert_eq!(edit.range, Range::new(Position::new(3, 4), Position::new(3, 6)));
        assert_eq!(push.commit_characters.as_deref(), Some(&[".".to_owned()][..]));
        assert_eq!(push.insert_text_format, Some(lsp_types::InsertTextFormat::SNIPPET));
        assert_eq!(push.insert_text_mode, Some(lsp_types::InsertTextMode::ADJUST_INDENTATION));
        assert_eq!(push.data, Some(json!({ "file": 7 })));
        // An item's own values win; without textEditText the label is the text.
        let lsp_types::CompletionTextEdit::Edit(edit) = pop.text_edit.as_ref().unwrap() else {
            panic!("expected a plain edit");
        };
        assert_eq!(edit.new_text, "pop");
        assert_eq!(pop.commit_characters.as_deref(), Some(&[][..]));
        assert_eq!(pop.insert_text_format, Some(lsp_types::InsertTextFormat::PLAIN_TEXT));
        assert_eq!(pop.data, Some(json!(1)));
        let lsp_types::CompletionTextEdit::Edit(edit) = len.text_edit.as_ref().unwrap() else {
            panic!("expected a plain edit");
        };
        assert_eq!(edit.new_text, "len()");

        let resolved = client.completion_resolve(push.clone());
        let request = server.recv();
        assert_eq!(request["method"], "completionItem/resolve");
        assert_eq!(request["params"]["data"]["file"], 7);
        server.respond(&request, json!({ "label": "push", "detail": "fn push(&mut self, value: T)" }));
        assert_eq!(block_on(resolved).unwrap().detail.as_deref(), Some("fn push(&mut self, value: T)"));
    }

    #[test]
    fn item_defaults_insert_replace_range() {
        let insert = json!({ "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 2 } });
        let replace = json!({ "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 5 } });
        let mut list = json!({
            "isIncomplete": false,
            "itemDefaults": { "editRange": { "insert": insert, "replace": replace } },
            "items": [{ "label": "value" }],
        });
        expand_item_defaults(&mut list);
        assert!(list.get("itemDefaults").is_none());
        assert_eq!(list["items"][0]["textEdit"], json!({ "newText": "value", "insert": insert, "replace": replace }));
        // A plain array has no defaults.
        let mut array = json!([{ "label": "value" }]);
        expand_item_defaults(&mut array);
        assert_eq!(array, json!([{ "label": "value" }]));
    }

    #[test]
    fn server_errors() {
        let (client, mut server, _events) = initialized(json!({}));
        let uri = path_to_uri(Path::new("/x.go"));
        let hover = client.hover(uri, Position::new(0, 0));
        let request = server.recv();
        server.send(json!({
            "jsonrpc": "2.0",
            "id": request["id"],
            "error": { "code": -32802, "message": "content modified" },
        }));
        assert_eq!(
            block_on(hover).unwrap_err(),
            Error::Server {
                code: -32802,
                message: "content modified".into()
            }
        );
        // A result of the wrong shape.
        let hover = client.hover(path_to_uri(Path::new("/x.go")), Position::new(0, 0));
        let request = server.recv();
        server.respond(&request, json!(42));
        assert!(matches!(block_on(hover), Err(Error::Protocol(_))));
    }

    #[test]
    fn apply_edit_round_trip() {
        let (_client, mut server, events) = initialized(json!({}));
        let uri = path_to_uri(Path::new("/q.cpp"));
        server.send(json!({
            "jsonrpc": "2.0",
            "id": "edit-1",
            "method": "workspace/applyEdit",
            "params": {
                "label": "Apply fix",
                "edit": { "changes": { uri.as_str(): [{
                    "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 0 } },
                    "newText": "#include <mutex>\n",
                }] } },
            },
        }));
        let Event::ApplyEdit(request) = events.recv_blocking().unwrap() else {
            panic!("expected an edit");
        };
        assert_eq!(request.label.as_deref(), Some("Apply fix"));
        assert!(request.edit.changes.as_ref().unwrap().contains_key(&uri));
        request.respond(true, None);
        let answer = server.recv();
        assert_eq!(answer["id"], "edit-1");
        assert_eq!(answer["result"]["applied"], true);

        // Dropped unanswered: not applied.
        server.send(json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "workspace/applyEdit",
            "params": { "edit": {} },
        }));
        drop(events.recv_blocking().unwrap());
        let answer = server.recv();
        assert_eq!(answer["id"], 7);
        assert_eq!(answer["result"]["applied"], false);
    }

    #[test]
    fn other_server_requests() {
        let (_client, mut server, _events) = initialized(json!({}));
        server.send(json!({
            "jsonrpc": "2.0", "id": 1, "method": "workspace/configuration",
            "params": { "items": [{ "section": "gopls" }, { "section": "go" }] },
        }));
        assert_eq!(server.recv()["result"], json!([null, null]));
        server.send(json!({
            "jsonrpc": "2.0", "id": 2, "method": "window/workDoneProgress/create", "params": { "token": "x" },
        }));
        let answer = server.recv();
        assert_eq!(answer["id"], 2);
        assert!(answer.get("result").is_some() && answer.get("error").is_none());
        server.send(json!({ "jsonrpc": "2.0", "id": 3, "method": "workspace/workspaceFolders" }));
        let answer = server.recv();
        assert_eq!(answer["result"][0]["name"], "dove-lsp");
        server.send(json!({ "jsonrpc": "2.0", "id": 4, "method": "$/made-up" }));
        let answer = server.recv();
        assert_eq!(answer["id"], 4);
        assert_eq!(answer["error"]["code"], METHOD_NOT_FOUND);
    }

    #[test]
    fn configured_settings_are_sent_and_answer_by_section() {
        let (client, mut server, _events) = initialized(json!({}));
        let settings = json!({ "json": { "validate": { "enable": true } }, "html": { "format": { "wrapLineLength": 0 } } });
        client.configure(settings.clone()).unwrap();
        let sent = server.recv();
        assert_eq!(sent["method"], "workspace/didChangeConfiguration");
        assert_eq!(sent["params"]["settings"], settings);
        server.send(json!({
            "jsonrpc": "2.0", "id": 1, "method": "workspace/configuration",
            "params": { "items": [{ "section": "json" }, { "section": "html.format" }, { "section": "css" }, {}] },
        }));
        assert_eq!(
            server.recv()["result"],
            json!([{ "validate": { "enable": true } }, { "wrapLineLength": 0 }, null, settings])
        );
    }

    #[test]
    fn dropped_requests_are_cancelled() {
        let (client, mut server, _events) = initialized(json!({}));
        let hover = client.hover(path_to_uri(Path::new("/a.py")), Position::new(0, 0));
        let request = server.recv();
        drop(hover);
        let cancel = server.recv();
        assert_eq!(cancel["method"], "$/cancelRequest");
        assert_eq!(cancel["params"]["id"], request["id"]);
        // The late answer is ignored.
        server.respond(&request, Value::Null);
        let next = client.hover(path_to_uri(Path::new("/a.py")), Position::new(0, 0));
        let request = server.recv();
        server.respond(&request, Value::Null);
        assert_eq!(block_on(next).unwrap(), None);
    }

    #[test]
    fn closing_fails_pending_requests() {
        let (client, mut server, _events) = initialized(json!({}));
        let hover = client.hover(path_to_uri(Path::new("/a.ts")), Position::new(0, 0));
        let _ = server.recv();
        server.close();
        assert_eq!(block_on(hover).unwrap_err(), Error::Closed);
        assert!(client.wait_closed(Some(Duration::from_secs(5))));
        assert!(client.is_closed());
        assert_eq!(client.did_close(path_to_uri(Path::new("/a.ts"))), Err(Error::Closed));
        assert_eq!(
            block_on(client.hover(path_to_uri(Path::new("/a.ts")), Position::new(0, 0))).unwrap_err(),
            Error::Closed
        );
    }

    #[test]
    fn shutdown_then_exit() {
        let (client, mut server, _events) = initialized(json!({}));
        let shutdown = client.shutdown();
        let request = server.recv();
        assert_eq!(request["method"], "shutdown");
        server.respond(&request, Value::Null);
        block_on(shutdown).unwrap();
        let exit = server.recv();
        assert_eq!(exit["method"], "exit");
        assert!(exit.get("id").is_none());
    }

    fn file_uri(name: &str) -> Uri {
        path_to_uri(Path::new(env!("CARGO_MANIFEST_DIR")).join(name).as_path())
    }

    #[test]
    fn initialize_declares_the_editor_features() {
        let (client, mut server, _events) = connect("clangd");
        let _init = client.initialize(Path::new("/"), None);
        let request = server.recv();
        let text = &request["params"]["capabilities"]["textDocument"];
        assert_eq!(text["rename"]["prepareSupport"], true);
        assert_eq!(text["documentSymbol"]["hierarchicalDocumentSymbolSupport"], true);
        assert_eq!(text["formatting"]["dynamicRegistration"], false);
        assert_eq!(text["rangeFormatting"]["dynamicRegistration"], false);
        assert_eq!(text["signatureHelp"]["signatureInformation"]["parameterInformation"]["labelOffsetSupport"], true);
        assert_eq!(text["signatureHelp"]["signatureInformation"]["activeParameterSupport"], true);
        assert_eq!(text["signatureHelp"]["contextSupport"], true);
        assert_eq!(text["typeDefinition"]["linkSupport"], true);
        assert_eq!(text["implementation"]["linkSupport"], true);
        let kinds = &request["params"]["capabilities"]["workspace"]["symbol"]["symbolKind"]["valueSet"];
        assert_eq!(kinds.as_array().map(Vec::len), Some(26));
    }

    #[test]
    fn feature_capabilities_in_their_boolean_and_options_forms() {
        let (client, _server, _events) = initialized(json!({}));
        let none = client.info().unwrap();
        assert!(!none.has_rename() && !none.prepares_rename());
        assert!(!none.has_document_symbols() && !none.has_workspace_symbols());
        assert!(!none.has_formatting() && !none.has_range_formatting() && !none.has_signature_help());
        assert!(!none.has_type_definition() && !none.has_implementation());
        assert!(none.signature_triggers().is_empty() && none.signature_retriggers().is_empty());

        let (client, _server, _events) = initialized(json!({
            "renameProvider": true,
            "documentSymbolProvider": true,
            "workspaceSymbolProvider": true,
            "documentFormattingProvider": true,
            "documentRangeFormattingProvider": true,
            "typeDefinitionProvider": true,
            "implementationProvider": true,
            "signatureHelpProvider": {},
        }));
        let on = client.info().unwrap();
        assert!(on.has_rename() && !on.prepares_rename());
        assert!(on.has_document_symbols() && on.has_workspace_symbols() && on.has_formatting());
        assert!(on.has_range_formatting());
        assert!(on.has_type_definition() && on.has_implementation());
        assert!(on.has_signature_help());
        assert!(on.signature_triggers().is_empty());

        let (client, _server, _events) = initialized(json!({
            "renameProvider": false,
            "documentSymbolProvider": false,
            "workspaceSymbolProvider": false,
            "documentFormattingProvider": false,
            "documentRangeFormattingProvider": false,
            "typeDefinitionProvider": false,
            "implementationProvider": false,
        }));
        let off = client.info().unwrap();
        assert!(!off.has_rename() && !off.has_document_symbols() && !off.has_workspace_symbols());
        assert!(!off.has_formatting() && !off.has_type_definition() && !off.has_implementation());
        assert!(!off.has_range_formatting());

        let (client, _server, _events) = initialized(json!({
            "renameProvider": { "prepareProvider": true },
            "documentSymbolProvider": { "label": "Rust" },
            "workspaceSymbolProvider": { "resolveProvider": false },
            "documentFormattingProvider": { "workDoneProgress": false },
            "documentRangeFormattingProvider": { "workDoneProgress": false },
            "typeDefinitionProvider": { "documentSelector": null },
            "implementationProvider": { "documentSelector": null, "id": "impl" },
            "signatureHelpProvider": { "triggerCharacters": ["(", ","], "retriggerCharacters": [")"] },
        }));
        let options = client.info().unwrap();
        assert!(options.has_rename() && options.prepares_rename());
        assert!(options.has_document_symbols() && options.has_workspace_symbols() && options.has_formatting());
        assert!(options.has_range_formatting());
        assert!(options.has_type_definition() && options.has_implementation());
        assert_eq!(options.signature_triggers(), ["(", ","]);
        assert_eq!(options.signature_retriggers(), [")"]);

        // Options without prepareProvider, or with it off: no prepare.
        let (client, _server, _events) = initialized(json!({ "renameProvider": { "prepareProvider": false } }));
        let info = client.info().unwrap();
        assert!(info.has_rename() && !info.prepares_rename());
    }

    #[test]
    fn prepare_rename_in_its_three_forms() {
        let (client, mut server, _events) = initialized(json!({ "renameProvider": { "prepareProvider": true } }));
        let uri = file_uri("lib.rs");
        let range = json!({ "start": { "line": 2, "character": 3 }, "end": { "line": 2, "character": 8 } });
        let mut ask = |answer: Value| {
            let prepared = client.prepare_rename(uri.clone(), Position::new(2, 4));
            let request = server.recv();
            assert_eq!(request["method"], "textDocument/prepareRename");
            assert_eq!(request["params"]["textDocument"]["uri"], uri.as_str());
            assert_eq!(request["params"]["position"], json!({ "line": 2, "character": 4 }));
            server.respond(&request, answer);
            block_on(prepared).unwrap()
        };
        let expected = Range::new(Position::new(2, 3), Position::new(2, 8));
        assert_eq!(ask(range.clone()), Some(PrepareRenameResponse::Range(expected)));
        assert_eq!(
            ask(json!({ "range": range, "placeholder": "total" })),
            Some(PrepareRenameResponse::RangeWithPlaceholder { range: expected, placeholder: "total".into() })
        );
        assert_eq!(
            ask(json!({ "defaultBehavior": true })),
            Some(PrepareRenameResponse::DefaultBehavior { default_behavior: true })
        );
        assert_eq!(ask(Value::Null), None);
    }

    #[test]
    fn rename_returns_the_workspace_edit_or_the_servers_error() {
        let (client, mut server, _events) = initialized(json!({ "renameProvider": true }));
        let uri = file_uri("lib.rs");
        let other = file_uri("main.rs");
        let renamed = client.rename(uri.clone(), Position::new(2, 4), "sum".into());
        let request = server.recv();
        assert_eq!(request["method"], "textDocument/rename");
        assert_eq!(request["params"]["textDocument"]["uri"], uri.as_str());
        assert_eq!(request["params"]["position"], json!({ "line": 2, "character": 4 }));
        assert_eq!(request["params"]["newName"], "sum");
        let edit = |line: u32| {
            json!({
                "range": { "start": { "line": line, "character": 3 }, "end": { "line": line, "character": 8 } },
                "newText": "sum",
            })
        };
        server.respond(
            &request,
            json!({ "documentChanges": [
                { "textDocument": { "uri": uri, "version": 4 }, "edits": [edit(2)] },
                { "textDocument": { "uri": other, "version": null }, "edits": [edit(7), edit(9)] },
            ] }),
        );
        let Some(lsp_types::DocumentChanges::Edits(files)) = block_on(renamed).unwrap().unwrap().document_changes else {
            panic!("expected document changes");
        };
        assert_eq!(files.len(), 2);
        assert_eq!(files[1].text_document.uri, other);
        assert_eq!(files[1].edits.len(), 2);

        let refused = client.rename(uri, Position::new(0, 0), "fn".into());
        let request = server.recv();
        server.send(json!({
            "jsonrpc": "2.0",
            "id": request["id"],
            "error": { "code": -32602, "message": "Invalid name `fn`: not an identifier" },
        }));
        assert_eq!(
            block_on(refused).unwrap_err(),
            Error::Server { code: -32602, message: "Invalid name `fn`: not an identifier".into() }
        );
    }

    #[test]
    fn document_symbols_nested_and_flat() {
        let (client, mut server, _events) = initialized(json!({ "documentSymbolProvider": true }));
        let uri = file_uri("lib.rs");
        let range = |line: u32| json!({ "start": { "line": line, "character": 0 }, "end": { "line": line, "character": 9 } });
        let symbols = client.document_symbols(uri.clone());
        let request = server.recv();
        assert_eq!(request["method"], "textDocument/documentSymbol");
        assert_eq!(request["params"]["textDocument"]["uri"], uri.as_str());
        server.respond(
            &request,
            json!([{
                "name": "Queue", "kind": 23, "range": range(1), "selectionRange": range(1),
                "children": [{ "name": "push", "kind": 6, "detail": "fn(&mut self)", "range": range(4), "selectionRange": range(4) }],
            }]),
        );
        let Some(DocumentSymbolResponse::Nested(tree)) = block_on(symbols).unwrap() else {
            panic!("expected a tree");
        };
        assert_eq!(tree[0].name, "Queue");
        assert_eq!(tree[0].kind, lsp_types::SymbolKind::STRUCT);
        let children = tree[0].children.as_ref().unwrap();
        assert_eq!(children[0].name, "push");
        assert_eq!(children[0].selection_range.start.line, 4);

        let symbols = client.document_symbols(uri.clone());
        let request = server.recv();
        server.respond(
            &request,
            json!([{ "name": "push", "kind": 12, "containerName": "Queue", "location": { "uri": uri, "range": range(4) } }]),
        );
        let Some(DocumentSymbolResponse::Flat(list)) = block_on(symbols).unwrap() else {
            panic!("expected a flat list");
        };
        assert_eq!(list[0].container_name.as_deref(), Some("Queue"));
        assert_eq!(list[0].location.range.start.line, 4);

        let symbols = client.document_symbols(uri);
        let request = server.recv();
        server.respond(&request, Value::Null);
        assert_eq!(block_on(symbols).unwrap(), None);
    }

    #[test]
    fn workspace_symbols_with_and_without_a_range() {
        let (client, mut server, _events) = initialized(json!({ "workspaceSymbolProvider": true }));
        let uri = file_uri("lib.rs");
        let symbols = client.workspace_symbols("que".into());
        let request = server.recv();
        assert_eq!(request["method"], "workspace/symbol");
        assert_eq!(request["params"]["query"], "que");
        let range = json!({ "start": { "line": 1, "character": 11 }, "end": { "line": 1, "character": 16 } });
        server.respond(
            &request,
            json!([{ "name": "Queue", "kind": 23, "location": { "uri": uri, "range": range } }]),
        );
        let Some(WorkspaceSymbolResponse::Flat(list)) = block_on(symbols).unwrap() else {
            panic!("expected symbol information");
        };
        assert_eq!(list[0].name, "Queue");
        assert_eq!(list[0].location.range.start, Position::new(1, 11));

        // LSP 3.17's WorkspaceSymbol may name only the file.
        let symbols = client.workspace_symbols(String::new());
        let request = server.recv();
        assert_eq!(request["params"]["query"], "");
        server.respond(&request, json!([{ "name": "Queue", "kind": 23, "location": { "uri": uri } }]));
        let Some(WorkspaceSymbolResponse::Nested(list)) = block_on(symbols).unwrap() else {
            panic!("expected workspace symbols");
        };
        assert!(matches!(&list[0].location, lsp_types::OneOf::Right(place) if place.uri == uri));
    }

    #[test]
    fn formatting_sends_the_options_and_returns_the_edits() {
        let (client, mut server, _events) = initialized(json!({ "documentFormattingProvider": true }));
        let uri = file_uri("lib.rs");
        let options = FormattingOptions { tab_size: 4, insert_spaces: true, ..Default::default() };
        let edits = client.formatting(uri.clone(), options.clone());
        let request = server.recv();
        assert_eq!(request["method"], "textDocument/formatting");
        assert_eq!(request["params"]["textDocument"]["uri"], uri.as_str());
        assert_eq!(request["params"]["options"]["tabSize"], 4);
        assert_eq!(request["params"]["options"]["insertSpaces"], true);
        server.respond(
            &request,
            json!([
                { "range": { "start": { "line": 3, "character": 0 }, "end": { "line": 3, "character": 2 } }, "newText": "    " },
                { "range": { "start": { "line": 1, "character": 0 }, "end": { "line": 1, "character": 0 } }, "newText": "    " },
            ]),
        );
        let edits = block_on(edits).unwrap().unwrap();
        assert_eq!(edits.len(), 2);
        assert_eq!(edits[0].range, Range::new(Position::new(3, 0), Position::new(3, 2)));
        assert_eq!(edits[1].new_text, "    ");

        // Already formatted: null.
        let edits = client.formatting(uri, options);
        let request = server.recv();
        server.respond(&request, Value::Null);
        assert_eq!(block_on(edits).unwrap(), None);
    }

    #[test]
    fn signature_help_sends_its_context_and_reads_the_active_parameter() {
        let (client, mut server, _events) = initialized(json!({ "signatureHelpProvider": { "triggerCharacters": ["("] } }));
        let uri = file_uri("main.rs");
        let context = SignatureHelpContext {
            trigger_kind: lsp_types::SignatureHelpTriggerKind::TRIGGER_CHARACTER,
            trigger_character: Some("(".into()),
            is_retrigger: false,
            active_signature_help: None,
        };
        let help = client.signature_help(uri.clone(), Position::new(5, 12), Some(context));
        let request = server.recv();
        assert_eq!(request["method"], "textDocument/signatureHelp");
        assert_eq!(request["params"]["textDocument"]["uri"], uri.as_str());
        assert_eq!(request["params"]["position"], json!({ "line": 5, "character": 12 }));
        assert_eq!(request["params"]["context"]["triggerKind"], 2);
        assert_eq!(request["params"]["context"]["triggerCharacter"], "(");
        assert_eq!(request["params"]["context"]["isRetrigger"], false);
        server.respond(
            &request,
            json!({
                "signatures": [{
                    "label": "fn add(a: i32, b: i32) -> i32",
                    "documentation": { "kind": "markdown", "value": "Adds." },
                    "parameters": [{ "label": [7, 13] }, { "label": "b: i32" }],
                    "activeParameter": 1,
                }],
                "activeSignature": 0,
                "activeParameter": 0,
            }),
        );
        let help = block_on(help).unwrap().unwrap();
        assert_eq!(help.active_signature, Some(0));
        let signature = &help.signatures[0];
        assert_eq!(signature.active_parameter, Some(1));
        let parameters = signature.parameters.as_ref().unwrap();
        assert_eq!(parameters[0].label, lsp_types::ParameterLabel::LabelOffsets([7, 13]));
        assert_eq!(parameters[1].label, lsp_types::ParameterLabel::Simple("b: i32".into()));

        // Outside a call: null; and no context is no `context` field.
        let help = client.signature_help(uri, Position::new(0, 0), None);
        let request = server.recv();
        assert!(request["params"].get("context").is_none());
        server.respond(&request, Value::Null);
        assert_eq!(block_on(help).unwrap(), None);
    }

    #[test]
    fn type_definition_and_implementation() {
        let (client, mut server, _events) =
            initialized(json!({ "typeDefinitionProvider": true, "implementationProvider": true }));
        let uri = file_uri("main.rs");
        let target = file_uri("shape.rs");
        let range = json!({ "start": { "line": 3, "character": 11 }, "end": { "line": 3, "character": 16 } });

        let definition = client.type_definition(uri.clone(), Position::new(8, 9));
        let request = server.recv();
        assert_eq!(request["method"], "textDocument/typeDefinition");
        assert_eq!(request["params"]["textDocument"]["uri"], uri.as_str());
        assert_eq!(request["params"]["position"], json!({ "line": 8, "character": 9 }));
        server.respond(&request, json!({ "uri": target, "range": range }));
        match block_on(definition).unwrap() {
            Some(GotoDefinitionResponse::Scalar(location)) => {
                assert_eq!(location.uri, target);
                assert_eq!(location.range.start, Position::new(3, 11));
            }
            other => panic!("unexpected {other:?}"),
        }

        let implementations = client.implementation(uri.clone(), Position::new(1, 6));
        let request = server.recv();
        assert_eq!(request["method"], "textDocument/implementation");
        assert_eq!(request["params"]["position"], json!({ "line": 1, "character": 6 }));
        server.respond(
            &request,
            json!([
                { "targetUri": target, "targetRange": range, "targetSelectionRange": range },
                { "targetUri": uri, "targetRange": range, "targetSelectionRange": range },
            ]),
        );
        match block_on(implementations).unwrap() {
            Some(GotoDefinitionResponse::Link(links)) => {
                assert_eq!(links.len(), 2);
                assert_eq!(links[0].target_uri, target);
                assert_eq!(links[1].target_selection_range.start.character, 11);
            }
            other => panic!("unexpected {other:?}"),
        }

        let none = client.implementation(uri, Position::new(0, 0));
        let request = server.recv();
        server.respond(&request, Value::Null);
        assert!(block_on(none).unwrap().is_none());
    }
}
