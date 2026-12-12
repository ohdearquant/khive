//! Handler table, inventory registration, and runtime dispatch for the blob pack.

use async_trait::async_trait;
use serde_json::Value;

use khive_runtime::pack::PackRuntime;
use khive_runtime::{KhiveRuntime, NamespaceToken, RuntimeError, VerbRegistry};
use khive_types::{HandlerDef, IdResolutionMode, ParamDef, Visibility};

use crate::{handlers, BlobPack, PACK_NAME};

pub(crate) static BLOB_HANDLERS: [HandlerDef; 9] = [
    HandlerDef {
        name: "blob.import",
        description: "Stream a regular file beneath the server import root into the blob store; return content_ref and size, never bytes.",
        visibility: Visibility::Verb,
        category: khive_types::VerbCategory::Commissive,
        params: &[
            ParamDef { name: "path", param_type: "string", required: true, description: "Server path under ~/.khive/imports or KHIVE_IMPORT_FROM_ROOT; no traversal or symlinks.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "media_type", param_type: "string", required: false, description: "Optional media type echoed in the import receipt.", resolution_mode: IdResolutionMode::NotApplicable },
        ],
    },
    HandlerDef {
        name: "blob.export",
        description: "Atomically write a blob beneath the server export root; return path and size, never bytes.",
        visibility: Visibility::Verb,
        category: khive_types::VerbCategory::Commissive,
        params: &[
            ParamDef { name: "content_ref", param_type: "string", required: true, description: "64-character lowercase hex BLAKE3 content reference.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "path", param_type: "string", required: true, description: "Server destination under ~/.khive/exports or KHIVE_SAVE_TO_ROOT, using save_to path policy.", resolution_mode: IdResolutionMode::NotApplicable },
        ],
    },
    HandlerDef {
        name: "blob.put",
        description: "Store bytes (base64) in the content-addressed \
                       blob store; returns the BLAKE3 ContentRef. Idempotent — identical content \
                       returns the same ref without a re-write.",
        visibility: Visibility::Verb,
        category: khive_types::VerbCategory::Commissive,
        params: &[ParamDef {
            name: "bytes",
            param_type: "string",
            required: true,
            description: "Base64-encoded object content.",
            resolution_mode: IdResolutionMode::NotApplicable,
        }],
    },
    HandlerDef {
        name: "blob.get",
        description: "Read an object by ContentRef as base64 bytes, or as UTF-8 text with as=\"text\". \
                       Text mode refuses invalid UTF-8. Ranges select from the verified whole object.",
        visibility: Visibility::Verb,
        category: khive_types::VerbCategory::Assertive,
        params: &[
            ParamDef {
                name: "content_ref",
                param_type: "string",
                required: true,
                description: "64-char lowercase-hex BLAKE3 content reference returned by blob.put.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "range",
                param_type: "object",
                required: false,
                description: "Base64 reads only: { offset, length } in bytes. Offset defaults to zero; omitted or null length selects through the end.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "as",
                param_type: "string",
                required: false,
                description: "Set to text to return UTF-8 text instead of base64 bytes.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "line_range",
                param_type: "object",
                required: false,
                description: "Text mode only: { offset, length } in zero-based lines, retaining line terminators. Offset defaults to zero; omitted or null length selects through the end.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "char_range",
                param_type: "object",
                required: false,
                description: "Text mode only: { offset, length } in zero-based Unicode scalar values, applied after line_range. Offset defaults to zero; omitted or null length selects through the end.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    HandlerDef {
        name: "blob.stat",
        description: "Report whether an object exists and its size, without hydrating its bytes \
                       or implying any lease or reservation. Digest verification happens on the \
                       blob.get read path, where the bytes are already fetched.",
        visibility: Visibility::Verb,
        category: khive_types::VerbCategory::Assertive,
        params: &[ParamDef {
            name: "content_ref",
            param_type: "string",
            required: true,
            description: "64-char lowercase-hex BLAKE3 content reference returned by blob.put.",
            resolution_mode: IdResolutionMode::NotApplicable,
        }],
    },
    HandlerDef {
        name: "blob.begin",
        description: "Begin a sequential upload, or return an existing known content reference without staging.",
        visibility: Visibility::Verb,
        category: khive_types::VerbCategory::Declaration,
        params: &[
            ParamDef {
                name: "size",
                param_type: "integer",
                required: true,
                description: "Declared total bytes, at most 64 MiB.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "content_ref",
                param_type: "string",
                required: false,
                description: "Optional BLAKE3 reference; checked at commit, with an existence shortcut at begin.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    HandlerDef {
        name: "blob.put_part",
        description: "Append a base64 part at next_index; an identical tail retry is acknowledged without appending.",
        visibility: Visibility::Verb,
        category: khive_types::VerbCategory::Declaration,
        params: &[
            ParamDef {
                name: "upload_id",
                param_type: "string",
                required: true,
                description: "32-character lowercase hex upload capability returned by blob.begin.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "index",
                param_type: "integer",
                required: true,
                description: "Zero-based next part index, or the last accepted index for an identical retry.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "bytes",
                param_type: "string",
                required: true,
                description: "Base64 part, decoded length no greater than the returned part_limit.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    HandlerDef {
        name: "blob.commit",
        description: "Verify declared size and optional reference, then publish the staged object; consumes the upload id.",
        visibility: Visibility::Verb,
        category: khive_types::VerbCategory::Declaration,
        params: &[
            ParamDef {
                name: "upload_id",
                param_type: "string",
                required: true,
                description: "32-character lowercase hex upload capability returned by blob.begin.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    HandlerDef {
        name: "blob.abort",
        description: "Discard a staged upload and invalidate its process-local capability.",
        visibility: Visibility::Verb,
        category: khive_types::VerbCategory::Declaration,
        params: &[
            ParamDef {
                name: "upload_id",
                param_type: "string",
                required: true,
                description: "32-character lowercase hex upload capability returned by blob.begin.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
];

struct BlobPackFactory;

impl khive_runtime::PackFactory for BlobPackFactory {
    khive_runtime::pack_factory_metadata!(BlobPack);

    fn create(&self, runtime: KhiveRuntime) -> Box<dyn khive_runtime::PackRuntime> {
        Box::new(BlobPack::new(runtime))
    }
}

inventory::submit! { khive_runtime::PackRegistration(&BlobPackFactory) }

#[async_trait]
impl PackRuntime for BlobPack {
    khive_runtime::pack_runtime_metadata!();

    fn host_state(&self) -> Option<std::sync::Arc<dyn std::any::Any + Send + Sync>> {
        if self.runtime().is_read_only() || self.runtime().blob_store().is_none() {
            None
        } else {
            Some(self.uploads.clone())
        }
    }

    async fn dispatch(
        &self,
        verb: &str,
        params: Value,
        _registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        if matches!(verb, "blob.import" | "blob.export") && !self.file_transfers_enabled {
            return Err(RuntimeError::InvalidInput(format!(
                "{verb}: server file transfers are disabled; enable [blob] file_transfers = true or KHIVE_FILE_TRANSFERS=1"
            )));
        }
        match verb {
            "blob.import" => {
                crate::file_handlers::handle_import(self.runtime(), &self.uploads, token, params)
                    .await
            }
            "blob.export" => crate::file_handlers::handle_export(self.runtime(), params).await,
            "blob.put" => handlers::handle_put(self.runtime(), token, params).await,
            "blob.get" => handlers::handle_get(self.runtime(), token, params).await,
            "blob.stat" => handlers::handle_stat(self.runtime(), token, params).await,
            "blob.begin" => handlers::handle_begin(&self.uploads, token, params).await,
            "blob.put_part" => handlers::handle_put_part(&self.uploads, params).await,
            "blob.commit" => handlers::handle_commit(&self.uploads, params).await,
            "blob.abort" => handlers::handle_abort(&self.uploads, params).await,
            _ => Err(RuntimeError::InvalidInput(format!(
                "{PACK_NAME} pack does not handle verb {verb:?}"
            ))),
        }
    }
}
