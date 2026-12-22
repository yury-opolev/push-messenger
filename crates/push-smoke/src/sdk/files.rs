//! The files scenario: two apps opted in to files exchange a generated PDF, and a file over
//! the largest size is refused (docs/attachments.md).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use push_sdk::{
    AttachmentInfo, AttachmentKind, ClientMsgId, ConversationId, Event, FileSource, Message,
    OutgoingFile,
};

use super::{App, become_contacts, fetch_through_link, sdk_step, sha256};
use crate::auth::Auth;
use crate::{STEP_TIMEOUT, Target};

/// The PDF the scenario sends: above the 8 MiB of one request, so it goes in chunks.
const PDF_BYTES: usize = 20_000_000;
/// The file the scenario expects to be refused, over the default largest file of 25 MiB.
const OVERSIZED_BYTES: usize = 30_000_000;
const CAPTION: &str = "smoke file";
const PDF_NAME: &str = "smoke report.pdf";
/// How long uploading a file in chunks and storing its message may take.
const FILE_TIMEOUT: Duration = Duration::from_secs(120);

/// Runs the files scenario: Hank and Ida become contacts; Hank sends a generated 20 MB PDF
/// from a file on disk, in resumable chunks; Ida's app receives it with its name, type, size
/// and SHA-256, downloads it (checked against that SHA-256) and fetches it through a signed
/// link as a browser would: 200 with the file's type and `nosniff`, and 403 once the
/// signature is tampered with. A 30 MB file is refused. A deployment that does not accept
/// files fails it, saying so.
pub(crate) async fn files(target: &Target, auth: &Auth<'_>) -> anyhow::Result<()> {
    let mut hank = App::enroll(target, auth, "hank", false, true).await?;
    let mut ida = App::enroll(target, auth, "ida", false, true).await?;
    let chat = become_contacts(&mut hank, &mut ida).await?;

    let started = Instant::now();
    let limit = hank.client.attachment_max_file_bytes();
    if limit.is_some_and(|limit| limit < PDF_BYTES as u64) {
        sdk_step("the largest file is under 20 MB: the files scenario is skipped");
        return Ok(());
    }
    let pdf = generated_pdf(PDF_BYTES);
    let path = write_file(target, &pdf)?;
    let sent = send_pdf(&mut hank, chat, &path).await;
    let _ = std::fs::remove_file(&path);
    let Some(sent) = sent? else {
        return Ok(());
    };
    let received = receive(&mut ida, sent).await?;
    let info = check_received(&received, &pdf)?;
    sdk_step(&format!(
        "hank sent a {} byte PDF and ida's app received it as {:?} after {} ms",
        pdf.len(),
        info.file_name,
        started.elapsed().as_millis()
    ));

    download_and_link(target, &ida, &received, &pdf).await?;
    refuse_oversized(&mut hank, chat).await?;
    let _ = (hank.database, ida.database, hank.password, ida.password);
    Ok(())
}

/// A PDF of `size` bytes with a header, a filler and a trailer.
fn generated_pdf(size: usize) -> Vec<u8> {
    const HEADER: &[u8] = b"%PDF-1.7\n";
    const TRAILER: &[u8] = b"\n%%EOF\n";
    let mut bytes = HEADER.to_vec();
    let filler = size - HEADER.len() - TRAILER.len();
    bytes.extend((0..filler).map(|index| b'a' + (index.wrapping_mul(31) % 26) as u8));
    bytes.extend_from_slice(TRAILER);
    bytes
}

/// `bytes` in a new file under the data directory.
fn write_file(target: &Target, bytes: &[u8]) -> anyhow::Result<PathBuf> {
    let name = format!("smoke-file-{}.pdf", uuid::Uuid::now_v7().simple());
    let path = PathBuf::from(target.data_dir.trim_end_matches('/')).join(name);
    std::fs::write(&path, bytes).context("write the PDF to the data directory")?;
    Ok(path)
}

/// Waits until the message with `id` is stored, or fails.
async fn stored(hank: &mut App, id: ClientMsgId, what: &str) -> anyhow::Result<Event> {
    hank.wait_for(what, FILE_TIMEOUT, |event| {
        matches!(event, Event::MessageSent(message) if message.client_msg_id == id)
            || matches!(event, Event::SendFailed { client_msg_id, .. } if *client_msg_id == id)
    })
    .await
}

/// Sends the file at `path` and waits until its message is stored. `None`: the policy
/// refuses PDFs, so the scenario has nothing to check.
async fn send_pdf(
    hank: &mut App,
    chat: ConversationId,
    path: &Path,
) -> anyhow::Result<Option<ClientMsgId>> {
    let file = OutgoingFile {
        name: PDF_NAME.to_owned(),
        source: FileSource::Path(path.to_owned()),
    };
    let echo = match hank.client.send_files(chat, vec![file], CAPTION).await {
        Ok(echo) => echo,
        Err(error) => return type_refused(&error),
    };
    let id = echo.client_msg_id;
    if let Event::SendFailed { error, .. } = stored(hank, id, "hank's file to be stored").await? {
        return type_refused(&error);
    }
    Ok(Some(id))
}

/// A refusal by the file policy skips the scenario; any other refusal fails it.
fn type_refused(error: &push_sdk::SdkError) -> anyhow::Result<Option<ClientMsgId>> {
    if error.code() == "type_not_allowed" {
        sdk_step("the file policy refuses PDFs: the files scenario is skipped");
        return Ok(None);
    }
    Err(files_refused(error))
}

/// What a refused send of files means: `not_available` is a deployment without files,
/// which the smoke test was told to expect.
fn files_refused(error: &push_sdk::SdkError) -> anyhow::Error {
    let code = error.code();
    if code == "not_available" {
        anyhow::anyhow!(
            "files are not available on the target ({code}): enable them in message-svc (attachments.files.enabled), or skip the files scenario with --files false (PUSH_SMOKE_FILES=false)"
        )
    } else {
        anyhow::anyhow!("hank's file was not sent: {code}")
    }
}

/// Ida's copy of the message with the file.
async fn receive(ida: &mut App, id: ClientMsgId) -> anyhow::Result<Message> {
    let Event::MessageAdded(received) = ida
        .wait_for(
            "ida's MessageAdded with the file",
            STEP_TIMEOUT,
            |event| matches!(event, Event::MessageAdded(message) if message.client_msg_id == id),
        )
        .await?
    else {
        unreachable!("the wait accepts only MessageAdded");
    };
    Ok(received)
}

/// The one file of `received`, when it is the PDF that was sent.
fn check_received<'a>(received: &'a Message, pdf: &[u8]) -> anyhow::Result<&'a AttachmentInfo> {
    if received.body.as_deref() != Some(CAPTION) {
        bail!("ida's app received the file without its caption");
    }
    let [info] = received.attachments.as_slice() else {
        bail!(
            "ida's app received {} attachments, not 1",
            received.attachments.len()
        );
    };
    let right = info.kind == AttachmentKind::File
        && info.media_type == "application/pdf"
        && info.file_name == PDF_NAME
        && info.size == pdf.len() as u64
        && info.sha256 == sha256(pdf);
    if !right {
        bail!("ida's app received the wrong file: {info:?}");
    }
    Ok(info)
}

/// Ida downloads the file, which must match its SHA-256, and fetches it through its link.
async fn download_and_link(
    target: &Target,
    ida: &App,
    received: &Message,
    pdf: &[u8],
) -> anyhow::Result<()> {
    let message = received
        .message_id
        .context("a received message has a message id")?;
    let info = received
        .attachments
        .first()
        .context("a received file has its attachment")?;
    let downloaded = ida
        .client
        .download_attachment(message, info.id)
        .await
        .context("ida downloads the file")?;
    if downloaded != pdf || sha256(&downloaded) != info.sha256 {
        bail!("the downloaded file does not match what was sent");
    }
    sdk_step("ida downloaded the file: the bytes and the SHA-256 as sent");
    let link = ida
        .client
        .attachment_link(message, info.id)
        .await
        .context("ida asks for a link to the file")?;
    fetch_through_link(target, &link.url, pdf, &info.media_type).await?;
    sdk_step(
        "the file's link serves it as application/pdf with nosniff; a tampered link is refused",
    );
    Ok(())
}

/// A file over the largest size is refused: before it is queued, with the limit `Ready`
/// carries, or by the server. It is never stored.
async fn refuse_oversized(hank: &mut App, chat: ConversationId) -> anyhow::Result<()> {
    let limit = hank.client.attachment_max_file_bytes();
    if limit.is_some_and(|limit| limit >= OVERSIZED_BYTES as u64) {
        sdk_step("the largest file is 30 MB or more: the refusal of a 30 MB file is not checked");
        return Ok(());
    }
    let file = OutgoingFile {
        name: "too big.pdf".to_owned(),
        source: FileSource::Bytes(generated_pdf(OVERSIZED_BYTES)),
    };
    match hank.client.send_files(chat, vec![file], "").await {
        Err(error) => sdk_step(&format!(
            "hank's app refused a {OVERSIZED_BYTES} byte file: {}",
            error.code()
        )),
        Ok(echo) => refused_by_the_server(hank, echo.client_msg_id).await?,
    }
    Ok(())
}

/// The server must refuse the queued file: its message fails.
async fn refused_by_the_server(hank: &mut App, id: ClientMsgId) -> anyhow::Result<()> {
    let ended = stored(hank, id, "hank's oversized file to end").await?;
    let Event::SendFailed { error, .. } = ended else {
        bail!("a {OVERSIZED_BYTES} byte file was accepted");
    };
    sdk_step(&format!(
        "the server refused a {OVERSIZED_BYTES} byte file: {}",
        error.code()
    ));
    Ok(())
}
