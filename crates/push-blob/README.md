# push-blob

Media-agnostic private byte providers for `push_domain::BlobStore`. Blob operations
accept no public download URLs, media names or caller-supplied object paths. Authorization and
metadata transactions belong to the service.

## Contract

`put(id, ByteStream, max_bytes)` streams through a single 5 MiB multipart buffer,
checks the running byte count before buffering each input chunk, and refuses to
replace an id (including concurrent creation). An upstream producer still owns
the allocation size of its individual chunks. Memory storage necessarily retains
the whole object; local/cloud providers do not buffer the whole input.

`get(id, Option<Range<u64>>)` returns `DomainResult<Option<BlobRead>>`.
Ranges are half-open and must fit entirely inside the object. Empty ranges are
supported, including at EOF. `size` is the response length and `total_size` the
whole object's length. `delete` is idempotent.

`list(before, page)` examines at most 256 entries and returns eligible ids with an
opaque continuation cursor. Keep `before` unchanged across pages. It uses object
modification time, not UUID time; use a safety grace period before deleting
unreferenced objects. Listings are not snapshots or ordered: empty nonterminal
pages and duplicates are possible. Continue until `next` is absent, not until a
page is empty. Azure/S3/GCS use native page tokens, including across restarts.
Local/memory retain at most one unordered iterator per owned namespace (published
and staging); a lost/replaced iterator explicitly restarts a safe sweep rather
than skipping unordered entries. Those sweeps may repeat work after a restart.
Young and foreign entries consume the scan budget too; no page scans the entire
namespace to fill its eligible results.

Published keys are `<configured prefix>/attachments/v1/<UUID>`. Uploads first use
`<configured prefix>/attachment-staging/v1/<random UUID>`, then atomic create-only copy. Cloud content
type is `application/octet-stream`; local files have no MIME metadata. Unsupported
conditional publication fails closed, never falling back to overwrite.

Input failure, size failure and cancellation before publication cannot expose
partial bytes. Abort and staging cleanup are attempted, including through a
Tokio drop guard. **As with any remote write, a lost response or cancellation
during atomic publication is indeterminate:** a complete, unreferenced final
object can exist. Callers must reconcile through metadata and age-gated orphan
scanning; do not assume an error proves absence. No implementation can provide
an atomic remote commit plus a guaranteed delivered acknowledgement.

Crashes/runtime shutdown or cleanup/network errors can leave incomplete multipart
uploads or completed staging objects. Configure provider lifecycle rules to
abort incomplete multipart uploads and expire the staging prefix, with a grace
period longer than every supported upload. `cleanup_staging(before, max)` is
also available through `dyn BlobStore` for bounded deletion of completed staging
objects (`max: u32`, returned count `u64`). Backends without staging default to
zero. Wrappers must forward the maintenance hook to their backing store. It never
deletes published objects. AWS's conditional multipart copy additionally needs
abort-incomplete-multipart lifecycle coverage on the published prefix. Never
expire the published prefix itself.

## Configuration

`config::BlobConfig` is a strict, serde-deserializable provider builder; `build()`
does not validate remote connectivity, authorization or conditional-copy support.
Use a private bucket/container or service-owned local directory.

* `Memory`, `Local { root }` (directory must exist).
* `Azure { account, container, identity }`: explicit `AzureIdentity::Managed`
  (optional client id, App Service `IDENTITY_ENDPOINT` supported) or
  `Workload { client_id, tenant_id, token_file }`. No account keys, SAS tokens,
  client secrets or CLI fallback.
* `S3 { bucket, region }`: explicit captured AWS web identity (`AWS_WEB_IDENTITY_TOKEN_FILE`,
  `AWS_ROLE_ARN`, optional `AWS_ROLE_SESSION_NAME`), ECS relative credentials,
  or EKS pod identity full URI/token-file use the native refreshing provider.
  Otherwise a lazy region-pinned AWS SDK standard chain supports shared profiles,
  role assumption, credential processes, SSO and IMDSv2. `AWS_PROFILE`
  (`AWS_DEFAULT_PROFILE` fallback), `AWS_CONFIG_FILE`, and
  `AWS_SHARED_CREDENTIALS_FILE` are captured. SDK credentials must carry a
  nonempty session token and future expiry: unexpiring inline/environment/profile
  static keys are refused, not silently sent to S3. Temporary SDK credentials
  are cached only until their refresh margin.
* `Gcs { bucket }`: ADC from `GOOGLE_APPLICATION_CREDENTIALS`, the standard
  gcloud ADC file, or metadata service. The maintained Google auth library
  supports service-account, authorized-user and external-account workload identity
  federation files. The explicit captured file path is honored; discovery and
  token exchange are lazy, and the token source handles caching and refresh.
* `DevelopmentS3 { bucket, region, endpoint, credentials }`: explicit compatible
  endpoint, no URL credentials/query/fragment. HTTPS is required off loopback
  unless the builder explicitly enables HTTP (for isolated cluster MinIO).
  Optional
  `CredentialFiles { access_key, secret_key, session_token }` accepts **paths**,
  never inline values. Files must contain nonempty UTF-8 secrets up to 16 KiB.
  Keep mounted files private. Static files are refused for native AWS endpoints;
  use them only for compatible providers without workload identity.

`BlobConfig::from_url(url, prefix)` returns a `BlobBuilder`. Supported URLs:
`memory://`, local `file:///...`, `s3://bucket`, `gs://bucket`, `gcs://bucket`,
`az://container` / `azure://container` (with an Azure account setting), and
`https://account.blob.core.windows.net/container`. Cloud URLs can include a
namespace (`s3://bucket/nested/root`); it must match an explicit nonempty prefix
if both are provided, otherwise the embedded prefix is used. Query strings and
credentials in URLs are refused. Configure a namespace once, never from an
attachment caller's input. The internal `attachments/v1` and
`attachment-staging/v1` paths are appended to that namespace; a configured
`attachments/` prefix intentionally yields `attachments/attachments/v1/<UUID>`.

```rust,ignore
let store = BlobConfig::from_url("s3://private-bucket", "deployment/private")?
    .with_endpoint("https://minio.namespace.svc")
    .with_path_style(true)
    .build().await?;
```

`BlobConfig::builder(prefix)` offers the same settings for typed configurations.
Builder options include `with_endpoint`, `with_path_style`, `with_allow_http`
and `with_credential_files`. Azure endpoint overrides retain explicit workload
or managed identity; they do not enable account keys or other fallback.

`BlobConfig::from_lookup(&lookup) -> DomainResult<BlobBuilder>` captures settings
from a supplied `Fn(&str) -> Option<String>`, including identity inputs. Build
with `.build().await`. It reads:

* `PUSH_ATTACHMENT_STORE_URL` (required), `PUSH_ATTACHMENT_STORE_PREFIX` (optional);
* `PUSH_ATTACHMENT_STORE_AZURE_ACCOUNT` (or `AZURE_STORAGE_ACCOUNT`),
  `PUSH_ATTACHMENT_STORE_AZURE_ENDPOINT`;
* `PUSH_ATTACHMENT_STORE_S3_REGION`, `PUSH_ATTACHMENT_STORE_S3_ENDPOINT`,
  `PUSH_ATTACHMENT_STORE_S3_PATH_STYLE`, `PUSH_ATTACHMENT_STORE_S3_ACCESS_KEY_FILE`,
  `PUSH_ATTACHMENT_STORE_S3_SECRET_KEY_FILE`,
  optional `PUSH_ATTACHMENT_STORE_S3_SESSION_TOKEN_FILE`;
* `PUSH_ATTACHMENT_STORE_ALLOW_HTTP` (explicit endpoint opt-in);
* the standard AWS identity variables above, `AWS_REGION`/`AWS_DEFAULT_REGION`,
  `AZURE_CLIENT_ID`, `AZURE_TENANT_ID`, `AZURE_FEDERATED_TOKEN_FILE`, `AZURE_AUTHORITY_HOST`,
  `IDENTITY_ENDPOINT`, `GOOGLE_APPLICATION_CREDENTIALS`,
  `AWS_PROFILE`, `AWS_DEFAULT_PROFILE`, `AWS_CONFIG_FILE`,
  `AWS_SHARED_CREDENTIALS_FILE`.

The older `PUSH_ATTACHMENT_AZURE_*` / `PUSH_ATTACHMENT_S3_*` names remain aliases;
the `PUSH_ATTACHMENT_STORE_*` settings take precedence.

Boolean values are `true`/`false` or `1`/`0`; invalid spellings fail closed.
Default endpoint override path style is enabled; off-loopback HTTP is disabled.
URL/config parsing never accesses real process environment when a custom lookup
is supplied. Cloud libraries can still consult their standard identity environment, metadata
servers and well-known credential files lazily when the first request requires
credentials. This is separate from application configuration parsing.

For example:

```json
{"provider":"azure","account":"account","container":"private","identity":{"kind":"managed","client_id":null}}
```

Provider/config Debug and returned provider errors are redacted; do not log raw
third-party provider errors or credential files.

## Validation

Rust 1.91.1 or newer is required by the patched AWS SDK runtime.

```powershell
$env:CARGO_TARGET_DIR='C:\Users\yurio\Documents\github\push-messenger\target'
cargo test --locked -p push-blob --test contract --test config
```

The optional MinIO contract needs a disposable, otherwise empty bucket plus
`PUSH_BLOB_MINIO_ENDPOINT`, `PUSH_BLOB_MINIO_BUCKET`,
`PUSH_BLOB_MINIO_ACCESS_KEY_FILE`, `PUSH_BLOB_MINIO_SECRET_KEY_FILE`:

```powershell
cargo test --locked -p push-blob --test contract minio_contract -- --ignored
```

Cloud authorization, provider lifecycle policy and egress must additionally be
validated against the deployed environment.
