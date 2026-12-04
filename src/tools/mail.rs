use std::env;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use tempfile::NamedTempFile;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};

const MAIL_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_MAIL_OUTPUT: usize = 128 * 1024;
const MAX_MAIL_QUERY_BYTES: usize = 1024;
const MAX_MAIL_SUBJECT_BYTES: usize = 512;
const MAX_MAIL_BODY_BYTES: usize = 512 * 1024;
const MAX_MAIL_ATTACHMENTS: usize = 8;
const MAX_MAIL_ATTACHMENT_PATH_BYTES: usize = 4096;
const RECENT_ATTACHMENT_SCAN_LIMIT: usize = 2_000;
const DATED_ATTACHMENT_SCAN_LIMIT: usize = 10_000;
const RECENT_ATTACHMENT_CANDIDATE_LIMIT: usize = 25;

pub async fn search(query: &str, mailbox_scope: &str, limit: usize) -> Result<String> {
    validate_search_query("mail_search", query)?;
    validate_mailbox_scope(mailbox_scope)?;
    validate_result_limit("mail_search", limit, 100)?;
    let script = r#"
on run argv
    set queryText to item 1 of argv
    set resultLimit to (item 2 of argv) as integer
    set mailboxScope to item 3 of argv
    set scanLimit to (item 4 of argv) as integer
    set outputLines to {}
    ignoring case
        tell application "Mail"
            if mailboxScope is "inbox" then
                set sourceMailbox to inbox
            else if mailboxScope is "trash" then
                set sourceMailbox to trash mailbox
            else if mailboxScope is "junk" then
                set sourceMailbox to junk mailbox
            else if mailboxScope is "sent" then
                set sourceMailbox to sent mailbox
            else
                set sourceMailbox to drafts mailbox
            end if
            if queryText is "" then set scanLimit to resultLimit
            set scanCount to count messages of sourceMailbox
            if scanCount is greater than scanLimit then set scanCount to scanLimit
            if scanCount is 0 then return ""
            set messageItems to get messages 1 thru scanCount of sourceMailbox
            repeat with messageItem in messageItems
                set messageSubject to subject of messageItem
                set messageSender to sender of messageItem
                if queryText is "" or messageSubject contains queryText or messageSender contains queryText then
                    set attachmentCount to count of mail attachments of messageItem
                    set end of outputLines to ((id of messageItem) as text) & tab & messageSender & tab & messageSubject & tab & ((date received of messageItem) as text) & tab & (attachmentCount as text)
                    if (count of outputLines) is greater than or equal to resultLimit then exit repeat
                end if
            end repeat
        end tell
    end ignoring
    return joinLines(outputLines)
end run

on joinLines(itemsList)
    set oldDelimiters to AppleScript's text item delimiters
    set AppleScript's text item delimiters to linefeed
    set joinedText to itemsList as text
    set AppleScript's text item delimiters to oldDelimiters
    return joinedText
end joinLines
"#;
    let output = run_osascript(
        script,
        &[
            query,
            &limit.to_string(),
            mailbox_scope,
            &RECENT_ATTACHMENT_SCAN_LIMIT.to_string(),
        ],
    )
    .await?;
    Ok(if output.trim().is_empty() {
        format!("no matching messages in {mailbox_scope}")
    } else {
        format!(
            "mailbox: {mailbox_scope}\nscan: newest-first, at most {RECENT_ATTACHMENT_SCAN_LIMIT} messages\nid\tsender\tsubject\tdate\tattachments\n{output}"
        )
    })
}

pub async fn recent_attachments(
    query: &str,
    extension: &str,
    mailbox_scope: &str,
    limit: usize,
    after_date: &str,
) -> Result<String> {
    validate_search_query("mail_recent_attachments", query)?;
    validate_mailbox_scope(mailbox_scope)?;
    validate_attachment_extension(extension)?;
    validate_result_limit("mail_recent_attachments", limit, 20)?;
    let cutoff = parse_after_date(after_date)?;
    let invoice_query = invoice_like_query(query).to_string();
    let strict_query = query.contains('@').to_string();
    let (cutoff_enabled, cutoff_year, cutoff_month, cutoff_day) = cutoff
        .map(|(year, month, day)| (true, year, month, day))
        .unwrap_or((false, 0, 0, 0));
    let scan_limit = if cutoff_enabled {
        DATED_ATTACHMENT_SCAN_LIMIT
    } else {
        RECENT_ATTACHMENT_SCAN_LIMIT
    };
    let script = r#"
on run argv
    set queryText to item 1 of argv
    set extensionText to item 2 of argv
    set mailboxScope to item 3 of argv
    set resultLimit to (item 4 of argv) as integer
    set scanLimit to (item 5 of argv) as integer
    set candidateLimit to (item 6 of argv) as integer
    set invoiceQuery to (item 7 of argv) is "true"
    set strictQuery to (item 8 of argv) is "true"
    set cutoffEnabled to (item 9 of argv) is "true"
    set cutoffYear to (item 10 of argv) as integer
    set cutoffMonth to (item 11 of argv) as integer
    set cutoffDay to (item 12 of argv) as integer
    set matchingLines to {}
    set fallbackLines to {}
    ignoring case
        tell application "Mail"
            if mailboxScope is "inbox" then
                set sourceMailbox to inbox
            else if mailboxScope is "trash" then
                set sourceMailbox to trash mailbox
            else if mailboxScope is "junk" then
                set sourceMailbox to junk mailbox
            else if mailboxScope is "sent" then
                set sourceMailbox to sent mailbox
            else
                set sourceMailbox to drafts mailbox
            end if

            set allMessages to messages of sourceMailbox
            if cutoffEnabled then
                set cutoffDate to current date
                set year of cutoffDate to cutoffYear
                set month of cutoffDate to cutoffMonth
                set day of cutoffDate to cutoffDay
                set time of cutoffDate to 0
            end if
            set scanCount to count of allMessages
            if scanCount is greater than scanLimit then set scanCount to scanLimit
            if scanCount is 0 then return ""
            set messageItems to items 1 through scanCount of allMessages

            repeat with messageItem in messageItems
                set messageSubject to subject of messageItem
                set messageSender to sender of messageItem
                set messageDate to date received of messageItem
                if cutoffEnabled and messageDate < cutoffDate then exit repeat
                set messageId to id of messageItem
                set messageMatches to ((queryText is "") or (messageSubject contains queryText) or (messageSender contains queryText))
                if invoiceQuery and ((messageSubject contains "invoice") or (messageSubject contains "τιμολ") or (messageSubject contains "απυ") or (messageSubject contains "receipt") or (messageSubject contains "παραστατ") or (messageSubject contains "απόδειξ") or (messageSubject contains "αποδείξ")) then set messageMatches to true
                if (strictQuery is false) or messageMatches then
                    set attachmentItems to mail attachments of messageItem
                    repeat with attachmentIndex from 1 to count of attachmentItems
                        set attachmentItem to item attachmentIndex of attachmentItems
                        set attachmentName to name of attachmentItem
                        set extensionMatches to ((extensionText is "any") or (attachmentName ends with ("." & extensionText)))
                        set queryMatches to (messageMatches or (attachmentName contains queryText))
                        if invoiceQuery and ((attachmentName contains "invoice") or (attachmentName contains "τιμολ") or (attachmentName contains "απυ") or (attachmentName contains "receipt") or (attachmentName contains "παραστατ") or (attachmentName contains "απόδειξ") or (attachmentName contains "αποδείξ")) then set queryMatches to true
                        if extensionMatches then
                            set attachmentSize to 0
                            set isDownloaded to false
                            try
                                set attachmentSize to file size of attachmentItem
                            end try
                            try
                                set isDownloaded to downloaded of attachmentItem
                            end try
                            set rowText to (queryMatches as text) & tab & (messageId as text) & tab & messageSender & tab & messageSubject & tab & (messageDate as text) & tab & (attachmentIndex as text) & tab & attachmentName & tab & (attachmentSize as text) & tab & (isDownloaded as text)
                            if queryMatches then
                                set end of matchingLines to rowText
                            else
                                set end of fallbackLines to rowText
                            end if
                            if (count of matchingLines) is greater than or equal to resultLimit then exit repeat
                            if (strictQuery is false) and ((count of matchingLines) + (count of fallbackLines)) is greater than or equal to candidateLimit then exit repeat
                        end if
                    end repeat
                end if
                if (count of matchingLines) is greater than or equal to resultLimit then exit repeat
                if (strictQuery is false) and ((count of matchingLines) + (count of fallbackLines)) is greater than or equal to candidateLimit then exit repeat
            end repeat
        end tell
    end ignoring
    return joinLines(matchingLines & fallbackLines)
end run

on joinLines(itemsList)
    set oldDelimiters to AppleScript's text item delimiters
    set AppleScript's text item delimiters to linefeed
    set joinedText to itemsList as text
    set AppleScript's text item delimiters to oldDelimiters
    return joinedText
end joinLines
"#;
    let output = run_osascript(
        script,
        &[
            query,
            extension,
            mailbox_scope,
            &limit.to_string(),
            &scan_limit.to_string(),
            &RECENT_ATTACHMENT_CANDIDATE_LIMIT.to_string(),
            &invoice_query,
            &strict_query,
            &cutoff_enabled.to_string(),
            &cutoff_year.to_string(),
            &cutoff_month.to_string(),
            &cutoff_day.to_string(),
        ],
    )
    .await?;
    Ok(if output.trim().is_empty() {
        format!(
            "no matching {extension} attachments in the bounded newest-first scan of {mailbox_scope}"
        )
    } else {
        let candidate_count = output.lines().count();
        let query_match_count = output
            .lines()
            .filter(|line| line.starts_with("true\t"))
            .count();
        format!(
            "mailbox: {mailbox_scope}\nquery_matches: {query_match_count}\ncandidates: {candidate_count}\nafter_date: {}\nscan: newest-first, hard cap {scan_limit} messages; email-address queries are strict and skip unrelated attachments\nquery_match\tmessage_id\tsender\tsubject\tdate\tattachment_index\tattachment_name\tsize_bytes\tdownloaded\n{output}",
            if after_date.is_empty() {
                "none"
            } else {
                after_date
            }
        )
    })
}

pub async fn read(message_id: u64, mailbox_scope: &str) -> Result<String> {
    validate_message_id("mail_read", message_id)?;
    validate_mailbox_scope(mailbox_scope)?;
    let script = r#"
on run argv
    set targetId to (item 1 of argv) as integer
    set mailboxScope to item 2 of argv
    tell application "Mail"
        if mailboxScope is "inbox" then
            set sourceMailbox to inbox
        else if mailboxScope is "trash" then
            set sourceMailbox to trash mailbox
        else if mailboxScope is "junk" then
            set sourceMailbox to junk mailbox
        else if mailboxScope is "sent" then
            set sourceMailbox to sent mailbox
        else
            set sourceMailbox to drafts mailbox
        end if
        set matchingMessages to (every message of sourceMailbox whose id is targetId)
        if (count of matchingMessages) is 0 then return "message not found"
        set messageItem to item 1 of matchingMessages
        return "from: " & (sender of messageItem) & linefeed & "subject: " & (subject of messageItem) & linefeed & "date: " & ((date received of messageItem) as text) & linefeed & linefeed & (content of messageItem)
    end tell
end run
"#;
    run_osascript(script, &[&message_id.to_string(), mailbox_scope]).await
}

pub async fn list_attachments(message_id: u64, mailbox_scope: &str) -> Result<String> {
    validate_message_id("mail_list_attachments", message_id)?;
    validate_mailbox_scope(mailbox_scope)?;
    let script = r#"
on run argv
    set targetId to (item 1 of argv) as integer
    set mailboxScope to item 2 of argv
    tell application "Mail"
        if mailboxScope is "inbox" then
            set sourceMailbox to inbox
        else if mailboxScope is "trash" then
            set sourceMailbox to trash mailbox
        else if mailboxScope is "junk" then
            set sourceMailbox to junk mailbox
        else if mailboxScope is "sent" then
            set sourceMailbox to sent mailbox
        else
            set sourceMailbox to drafts mailbox
        end if
        set matchingMessages to (every message of sourceMailbox whose id is targetId)
        if (count of matchingMessages) is 0 then return "message not found"
        set messageItem to item 1 of matchingMessages
        set attachmentItems to mail attachments of messageItem
        if (count of attachmentItems) is 0 then return "no attachments"
        set outputLines to {}
        repeat with attachmentIndex from 1 to count of attachmentItems
            set attachmentItem to item attachmentIndex of attachmentItems
            set end of outputLines to (attachmentIndex as text) & tab & (name of attachmentItem) & tab & ((file size of attachmentItem) as text) & tab & ((downloaded of attachmentItem) as text)
        end repeat
        return my joinLines(outputLines)
    end tell
end run

on joinLines(itemsList)
    set oldDelimiters to AppleScript's text item delimiters
    set AppleScript's text item delimiters to linefeed
    set joinedText to itemsList as text
    set AppleScript's text item delimiters to oldDelimiters
    return joinedText
end joinLines
"#;
    let output = run_osascript(script, &[&message_id.to_string(), mailbox_scope]).await?;
    Ok(
        if matches!(output.as_str(), "no attachments" | "message not found") {
            output
        } else {
            format!("index\tname\tsize_bytes\tdownloaded\n{output}")
        },
    )
}

pub async fn save_attachment(
    message_id: u64,
    mailbox_scope: &str,
    attachment_index: usize,
    destination: &Path,
    overwrite: bool,
) -> Result<String> {
    validate_message_id("mail_save_attachment", message_id)?;
    validate_mailbox_scope(mailbox_scope)?;
    if attachment_index == 0 {
        bail!("attachment_index must be 1 or greater");
    }
    validate_attachment_path("mail_save_attachment", destination)?;
    validate_save_destination(destination, overwrite).await?;
    let temporary = attachment_staging_file(destination)?;
    let temporary_destination = temporary.path().to_path_buf();
    let script = r#"
on run argv
    set targetId to (item 1 of argv) as integer
    set mailboxScope to item 2 of argv
    set attachmentIndex to (item 3 of argv) as integer
    set destinationPath to item 4 of argv
    set destinationAlias to (POSIX file destinationPath) as alias
    tell application "Mail"
        if mailboxScope is "inbox" then
            set sourceMailbox to inbox
        else if mailboxScope is "trash" then
            set sourceMailbox to trash mailbox
        else if mailboxScope is "junk" then
            set sourceMailbox to junk mailbox
        else if mailboxScope is "sent" then
            set sourceMailbox to sent mailbox
        else
            set sourceMailbox to drafts mailbox
        end if
        set matchingMessages to (every message of sourceMailbox whose id is targetId)
        if (count of matchingMessages) is 0 then error "Message not found in the selected mailbox."
        set messageItem to item 1 of matchingMessages
        set attachmentItems to mail attachments of messageItem
        if attachmentIndex is greater than (count of attachmentItems) then error "Attachment index is out of range."
        set attachmentItem to item attachmentIndex of attachmentItems
        save attachmentItem in destinationAlias
        return name of attachmentItem
    end tell
end run
"#;
    let attachment_index = attachment_index.to_string();
    let destination_arg = temporary_destination.to_string_lossy().into_owned();
    let save_result = run_osascript(
        script,
        &[
            &message_id.to_string(),
            mailbox_scope,
            &attachment_index,
            &destination_arg,
        ],
    )
    .await;
    let saved_name = match save_result {
        Ok(name) => name,
        Err(error) => {
            let _ = tokio::fs::remove_file(&temporary_destination).await;
            return Err(error);
        }
    };
    let metadata = match tokio::fs::metadata(&temporary_destination).await {
        Ok(metadata) => metadata,
        Err(error) => {
            let _ = tokio::fs::remove_file(&temporary_destination).await;
            return Err(error).with_context(|| {
                format!(
                    "Mail reported success but did not save {}",
                    temporary_destination.display()
                )
            });
        }
    };
    if !metadata.is_file() {
        let _ = tokio::fs::remove_file(&temporary_destination).await;
        bail!(
            "Mail did not save a regular file at {}",
            temporary_destination.display()
        );
    }
    commit_attachment(temporary, destination, overwrite).await?;
    let metadata = tokio::fs::metadata(destination).await.with_context(|| {
        format!(
            "Mail reported success but did not save {}",
            destination.display()
        )
    })?;
    Ok(format!(
        "status: complete\nattachment: {saved_name}\npath: {}\nbytes: {}",
        destination.display(),
        metadata.len()
    ))
}

pub fn unique_destination(destination: &Path) -> PathBuf {
    if !destination.exists() {
        return destination.to_path_buf();
    }
    let stem = destination
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("attachment");
    let extension = destination
        .extension()
        .and_then(|value| value.to_str())
        .map(|value| format!(".{value}"))
        .unwrap_or_default();
    let parent = destination.parent().unwrap_or_else(|| Path::new("."));
    for suffix in 1_u32.. {
        let candidate = parent.join(format!("{stem} ({suffix}){extension}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    unreachable!()
}

pub fn configured_sender() -> Result<String> {
    let sender = env::var("FINN_MAIL_SENDER").ok();
    normalize_configured_sender(sender.as_deref())
}

fn normalize_configured_sender(sender: Option<&str>) -> Result<String> {
    let sender = sender
        .context(
            "Apple Mail sender is not configured. Choose a sender address in Finn Settings before sending email.",
        )?
        .trim();
    validate_sender(sender)?;
    Ok(sender.to_owned())
}

/// Resolves the configured address against enabled Apple Mail accounts without
/// creating a draft. A unique match is required before Finn asks the user to
/// approve a send; `send` repeats this check at the point of use.
pub async fn resolve_sender(sender: &str) -> Result<String> {
    validate_sender(sender)?;
    let script = r#"
on run argv
    set senderAddress to item 1 of argv
    set matchCount to 0
    set resolvedSender to ""
    tell application "Mail"
        ignoring case
            repeat with accountItem in accounts
                if enabled of accountItem then
                    repeat with configuredAddress in (email addresses of accountItem)
                        if (configuredAddress as text) is senderAddress then
                            set matchCount to matchCount + 1
                            set resolvedSender to configuredAddress as text
                            exit repeat
                        end if
                    end repeat
                end if
            end repeat
        end ignoring
    end tell
    if matchCount is 0 then error "The selected sender is not configured on an enabled Apple Mail account."
    if matchCount is greater than 1 then error "The selected sender matches more than one enabled Apple Mail account. Use an address assigned to only one account."
    return resolvedSender
end run
"#;
    let resolved = run_osascript(script, &[sender]).await?;
    let resolved = resolved.trim();
    validate_sender(resolved)?;
    if !resolved.eq_ignore_ascii_case(sender) {
        bail!("Apple Mail resolved a different sender address; the message was not created")
    }
    Ok(resolved.to_owned())
}

pub async fn send(
    sender: &str,
    to: &str,
    subject: &str,
    body: &str,
    attachments: &[PathBuf],
) -> Result<String> {
    validate_send_request(to, subject, body, attachments)?;
    validate_sender(sender)?;
    preflight_attachments(attachments).await?;
    let script = r#"
on run argv
    set recipientAddress to item 1 of argv
    set messageSubject to item 2 of argv
    set messageBody to item 3 of argv
    set senderAddress to item 4 of argv
    tell application "Mail"
        set matchCount to 0
        ignoring case
            repeat with accountItem in accounts
                if enabled of accountItem then
                    repeat with configuredAddress in (email addresses of accountItem)
                        if (configuredAddress as text) is senderAddress then
                            set matchCount to matchCount + 1
                            exit repeat
                        end if
                    end repeat
                end if
            end repeat
        end ignoring
        if matchCount is 0 then error "The selected sender is not configured on an enabled Apple Mail account."
        if matchCount is greater than 1 then error "The selected sender matches more than one enabled Apple Mail account. Use an address assigned to only one account."

        set outgoingMessage to make new outgoing message with properties {sender:senderAddress, subject:messageSubject, content:messageBody & return & return, visible:false}
        set actualSender to sender of outgoingMessage
        ignoring case
            if actualSender is not senderAddress then
                try
                    delete outgoingMessage
                end try
                error "Apple Mail selected a different sender; the message was not sent."
            end if
        end ignoring
        tell outgoingMessage
            make new to recipient at end of to recipients with properties {address:recipientAddress}
            repeat with argumentIndex from 5 to count of argv
                set attachmentPath to item argumentIndex of argv
                set attachmentFile to POSIX file attachmentPath
                tell content
                    make new attachment with properties {file name:attachmentFile} at after last paragraph
                end tell
            end repeat
            set sendSucceeded to send
        end tell
        if sendSucceeded is false then error "Apple Mail rejected the send request."
    end tell
    return "accepted"
end run
"#;
    let attachment_args = attachments
        .iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let mut args = vec![to, subject, body, sender];
    args.extend(attachment_args.iter().map(String::as_str));
    let result = run_osascript(script, &args).await?;
    if result.trim() != "accepted" {
        bail!("Apple Mail returned an unexpected send result: {result}");
    }
    Ok(format!(
        "status: accepted_by_apple_mail\nto: {to}\nsubject: {subject}\nsender: {sender}\nattachments: {}",
        attachments.len()
    ))
}

/// Enforces mail semantics independently from the model-facing JSON schema.
/// Callers should run this before confirmation; `send` repeats it immediately
/// before invoking Apple Mail so future callers cannot bypass the boundary.
pub fn validate_send_request(
    to: &str,
    subject: &str,
    body: &str,
    attachments: &[PathBuf],
) -> Result<()> {
    validate_recipient(to)?;
    if subject.trim().is_empty() {
        bail!("mail_send denied: add a non-empty subject before sending");
    }
    validate_bounded_text("mail_send subject", subject, MAX_MAIL_SUBJECT_BYTES, false)?;
    validate_bounded_text("mail_send body", body, MAX_MAIL_BODY_BYTES, true)?;
    validate_attachment_arguments("mail_send", attachments)
}

pub async fn preflight_attachments(attachments: &[PathBuf]) -> Result<()> {
    validate_attachment_arguments("mail_send", attachments)?;
    for attachment in attachments {
        validate_attachment(attachment).await?;
    }
    Ok(())
}

fn validate_recipient(recipient: &str) -> Result<()> {
    if !valid_email_address(recipient) {
        bail!(
            "mail_send denied: recipient must be one complete email address, for example name@example.com"
        );
    }
    Ok(())
}

fn validate_sender(sender: &str) -> Result<()> {
    if !valid_email_address(sender) {
        bail!("Apple Mail sender must be a valid configured email address")
    }
    Ok(())
}

fn valid_email_address(address: &str) -> bool {
    if address.trim() != address {
        return false;
    }
    let mut parts = address.split('@');
    let (Some(local), Some(domain), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    let local_valid = !local.is_empty()
        && local.len() <= 64
        && !local.starts_with('.')
        && !local.ends_with('.')
        && !local.contains("..")
        && local
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-/=?^_`{|}~.".contains(&byte));
    let labels = domain.split('.').collect::<Vec<_>>();
    let domain_valid = domain.len() <= 253
        && labels.len() >= 2
        && labels.iter().all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        });
    address.is_ascii() && address.len() <= 254 && local_valid && domain_valid
}

fn validate_search_query(tool: &str, query: &str) -> Result<()> {
    validate_bounded_text(tool, query, MAX_MAIL_QUERY_BYTES, false)
}

fn validate_result_limit(tool: &str, limit: usize, maximum: usize) -> Result<()> {
    if !(1..=maximum).contains(&limit) {
        bail!("{tool} limit must be between 1 and {maximum}; choose a smaller result count");
    }
    Ok(())
}

fn validate_message_id(tool: &str, message_id: u64) -> Result<()> {
    if message_id == 0 {
        bail!("{tool} message_id must be 1 or greater; use an ID returned by a mail search");
    }
    Ok(())
}

fn validate_bounded_text(
    field: &str,
    value: &str,
    maximum_bytes: usize,
    allow_message_whitespace: bool,
) -> Result<()> {
    if value.len() > maximum_bytes {
        bail!(
            "{field} is {} bytes; shorten it to {maximum_bytes} bytes or fewer",
            value.len()
        );
    }
    let invalid_control = value.chars().any(|character| {
        character.is_control()
            && !(allow_message_whitespace && matches!(character, '\n' | '\r' | '\t'))
    });
    if invalid_control {
        bail!("{field} contains unsupported control characters; remove them and retry");
    }
    Ok(())
}

fn validate_attachment_arguments(tool: &str, attachments: &[PathBuf]) -> Result<()> {
    if attachments.len() > MAX_MAIL_ATTACHMENTS {
        bail!(
            "{tool} accepts at most {MAX_MAIL_ATTACHMENTS} attachments; send fewer files or split them across separate user tasks"
        );
    }
    for attachment in attachments {
        validate_attachment_path(tool, attachment)?;
    }
    Ok(())
}

fn validate_attachment_path(tool: &str, path: &Path) -> Result<()> {
    let bytes = path.as_os_str().as_encoded_bytes();
    if bytes.is_empty() {
        bail!("{tool} attachment path must not be empty");
    }
    if bytes.len() > MAX_MAIL_ATTACHMENT_PATH_BYTES {
        bail!(
            "{tool} attachment path is {} bytes; shorten it to {MAX_MAIL_ATTACHMENT_PATH_BYTES} bytes or fewer",
            bytes.len()
        );
    }
    if bytes.contains(&0) {
        bail!("{tool} attachment path contains a NUL byte; choose a valid local path");
    }
    Ok(())
}

async fn validate_attachment(path: &Path) -> Result<()> {
    let metadata = tokio::fs::metadata(path)
        .await
        .with_context(|| format!("attachment does not exist: {}", path.display()))?;
    if !metadata.is_file() {
        bail!("attachment is not a file: {}", path.display());
    }
    Ok(())
}

fn validate_mailbox_scope(scope: &str) -> Result<()> {
    if matches!(scope, "inbox" | "trash" | "junk" | "sent" | "drafts") {
        Ok(())
    } else {
        bail!("unsupported mailbox '{scope}'; expected inbox, trash, junk, sent, or drafts")
    }
}

fn validate_attachment_extension(extension: &str) -> Result<()> {
    if matches!(
        extension,
        "any" | "pdf" | "doc" | "docx" | "xls" | "xlsx" | "csv" | "png" | "jpg" | "jpeg"
    ) {
        Ok(())
    } else {
        bail!("unsupported attachment extension '{extension}'")
    }
}

fn parse_after_date(value: &str) -> Result<Option<(i32, u32, u32)>> {
    if value.is_empty() {
        return Ok(None);
    }
    let mut parts = value.split('-');
    let year = parts
        .next()
        .and_then(|part| part.parse::<i32>().ok())
        .context("after_date must use YYYY-MM-DD")?;
    let month = parts
        .next()
        .and_then(|part| part.parse::<u32>().ok())
        .context("after_date must use YYYY-MM-DD")?;
    let day = parts
        .next()
        .and_then(|part| part.parse::<u32>().ok())
        .context("after_date must use YYYY-MM-DD")?;
    if parts.next().is_some() || !(1970..=9999).contains(&year) || !(1..=12).contains(&month) {
        bail!("after_date must be a valid YYYY-MM-DD date");
    }
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let max_day = match month {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    if day == 0 || day > max_day {
        bail!("after_date must be a valid YYYY-MM-DD date");
    }
    Ok(Some((year, month, day)))
}

fn invoice_like_query(query: &str) -> bool {
    let query = query.to_lowercase();
    [
        "invoice",
        "receipt",
        "τιμολ",
        "απυ",
        "παραστατ",
        "απόδειξ",
        "αποδείξ",
        "αποδειξ",
    ]
    .iter()
    .any(|keyword| query.contains(keyword))
}

async fn validate_save_destination(path: &Path, overwrite: bool) -> Result<()> {
    let parent = path
        .parent()
        .context("attachment destination must have a parent directory")?;
    let parent_metadata = tokio::fs::metadata(parent).await.with_context(|| {
        format!(
            "attachment destination directory does not exist: {}",
            parent.display()
        )
    })?;
    if !parent_metadata.is_dir() {
        bail!(
            "attachment destination parent is not a directory: {}",
            parent.display()
        );
    }
    match tokio::fs::metadata(path).await {
        Ok(metadata) if metadata.is_dir() => {
            bail!("attachment destination is a directory: {}", path.display())
        }
        Ok(_) if !overwrite => {
            bail!(
                "attachment destination exists and overwrite is false: {}",
                path.display()
            )
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| format!("cannot inspect {}", path.display()));
        }
    }
    Ok(())
}

fn attachment_staging_file(destination: &Path) -> Result<NamedTempFile> {
    let parent = destination
        .parent()
        .context("attachment destination must have a parent directory")?;
    let file_name = destination
        .file_name()
        .and_then(|name| name.to_str())
        .context("attachment destination must have a valid file name")?;
    let stem = destination
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or(file_name);
    let extension = destination
        .extension()
        .and_then(|value| value.to_str())
        .map(|value| format!(".{value}"))
        .unwrap_or_default();
    tempfile::Builder::new()
        .prefix(&format!(".{stem}.finn-"))
        .suffix(&format!(".tmp{extension}"))
        .tempfile_in(parent)
        .with_context(|| {
            format!(
                "cannot create Mail attachment staging file in {}",
                parent.display()
            )
        })
}

async fn commit_attachment(
    temporary: NamedTempFile,
    destination: &Path,
    overwrite: bool,
) -> Result<()> {
    let sync_file = temporary
        .reopen()
        .context("cannot reopen Mail attachment staging file")?;
    tokio::fs::File::from_std(sync_file)
        .sync_all()
        .await
        .context("cannot sync Mail attachment staging file")?;

    if overwrite && let Ok(metadata) = tokio::fs::metadata(destination).await {
        temporary
            .as_file()
            .set_permissions(metadata.permissions())
            .with_context(|| {
                format!(
                    "cannot preserve permissions while replacing {}",
                    destination.display()
                )
            })?;
    }

    let result = if overwrite {
        temporary.persist(destination)
    } else {
        temporary.persist_noclobber(destination)
    };
    result
        .map(drop)
        .map_err(|error| error.error)
        .with_context(|| {
            format!(
                "cannot commit saved attachment to {}{}",
                destination.display(),
                if overwrite {
                    ""
                } else {
                    " without replacing an existing file"
                }
            )
        })
}

async fn run_osascript(script: &str, args: &[&str]) -> Result<String> {
    if !cfg!(target_os = "macos") {
        bail!("Apple Mail tools require macOS.");
    }

    let mut command = Command::new("/usr/bin/osascript");
    command
        .arg("-")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = command.spawn().context("cannot start osascript")?;
    let mut stdin = child.stdin.take().context("cannot open osascript stdin")?;
    stdin.write_all(script.as_bytes()).await?;
    drop(stdin);

    let (status, stdout, stderr) =
        collect_bounded_output(child, MAX_MAIL_OUTPUT, MAIL_TIMEOUT).await?;
    let stdout = output_text(&stdout);
    let stderr = output_text(&stderr);
    if !status.success() {
        bail!(
            "Apple Mail operation failed: {}",
            if stderr.is_empty() {
                "unknown osascript error"
            } else {
                &stderr
            }
        );
    }
    Ok(stdout)
}

async fn collect_bounded_output(
    mut child: Child,
    max_bytes: usize,
    wait: Duration,
) -> Result<(ExitStatus, Vec<u8>, Vec<u8>)> {
    let mut stdout = child
        .stdout
        .take()
        .context("cannot capture osascript stdout")?;
    let mut stderr = child
        .stderr
        .take()
        .context("cannot capture osascript stderr")?;
    let mut stdout_bytes = Vec::new();
    let mut stderr_bytes = Vec::new();
    let mut stdout_done = false;
    let mut stderr_done = false;
    let mut status = None;
    let mut total = 0_usize;
    let mut stdout_chunk = [0_u8; 8192];
    let mut stderr_chunk = [0_u8; 8192];
    let deadline = tokio::time::sleep(wait);
    tokio::pin!(deadline);

    while status.is_none() || !stdout_done || !stderr_done {
        tokio::select! {
            read = stdout.read(&mut stdout_chunk), if !stdout_done => {
                let count = read.context("cannot read osascript stdout")?;
                if count == 0 {
                    stdout_done = true;
                } else if let Err(error) = append_bounded(
                    &mut stdout_bytes,
                    &stdout_chunk[..count],
                    &mut total,
                    max_bytes,
                ) {
                    terminate_child(&mut child, status.is_some()).await;
                    return Err(error);
                }
            }
            read = stderr.read(&mut stderr_chunk), if !stderr_done => {
                let count = read.context("cannot read osascript stderr")?;
                if count == 0 {
                    stderr_done = true;
                } else if let Err(error) = append_bounded(
                    &mut stderr_bytes,
                    &stderr_chunk[..count],
                    &mut total,
                    max_bytes,
                ) {
                    terminate_child(&mut child, status.is_some()).await;
                    return Err(error);
                }
            }
            result = child.wait(), if status.is_none() => {
                status = Some(result.context("cannot wait for osascript")?);
            }
            _ = &mut deadline => {
                terminate_child(&mut child, status.is_some()).await;
                bail!(
                    "MAIL_TIMEOUT: Apple Mail did not respond within {} seconds",
                    wait.as_secs()
                );
            }
        }
    }

    Ok((
        status.context("osascript exited without a status")?,
        stdout_bytes,
        stderr_bytes,
    ))
}

fn append_bounded(
    destination: &mut Vec<u8>,
    chunk: &[u8],
    total: &mut usize,
    max_bytes: usize,
) -> Result<()> {
    if chunk.len() > max_bytes.saturating_sub(*total) {
        bail!("MAIL_OUTPUT_LIMIT: Apple Mail returned more than {max_bytes} bytes");
    }
    destination.extend_from_slice(chunk);
    *total += chunk.len();
    Ok(())
}

async fn terminate_child(child: &mut Child, already_exited: bool) {
    if !already_exited {
        let _ = child.kill().await;
        let _ = child.wait().await;
    }
}

fn output_text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[tokio::test]
    async fn validates_attachment_files_before_opening_mail() {
        let temp = tempfile::tempdir().unwrap();
        let report = temp.path().join("report.xlsx");
        tokio::fs::write(&report, b"workbook").await.unwrap();

        assert!(
            preflight_attachments(std::slice::from_ref(&report))
                .await
                .is_ok()
        );
        assert!(
            preflight_attachments(&[temp.path().to_path_buf()])
                .await
                .is_err()
        );
        assert!(
            preflight_attachments(&[temp.path().join("missing.xlsx")])
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn validates_attachment_save_destinations() {
        let temp = tempfile::tempdir().unwrap();
        let destination = temp.path().join("invoice.pdf");

        validate_save_destination(&destination, false)
            .await
            .unwrap();
        tokio::fs::write(&destination, b"old").await.unwrap();
        assert!(
            validate_save_destination(&destination, false)
                .await
                .is_err()
        );
        validate_save_destination(&destination, true).await.unwrap();
        assert_eq!(tokio::fs::read(&destination).await.unwrap(), b"old");

        let missing_parent = temp.path().join("missing").join("invoice.pdf");
        assert!(
            validate_save_destination(&missing_parent, false)
                .await
                .is_err()
        );

        let temporary = attachment_staging_file(&destination).unwrap();
        assert_eq!(temporary.path().parent(), destination.parent());
        assert_ne!(temporary.path(), destination);
        assert_eq!(
            temporary
                .path()
                .extension()
                .and_then(|value| value.to_str()),
            Some("pdf")
        );
        assert!(
            temporary
                .path()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with('.')
        );
    }

    #[tokio::test]
    async fn commits_staged_attachments_without_cross_volume_moves_or_clobbering() {
        let temp = tempfile::tempdir().unwrap();
        let destination = temp.path().join("invoice.pdf");

        let temporary = attachment_staging_file(&destination).unwrap();
        std::fs::write(temporary.path(), b"first").unwrap();
        commit_attachment(temporary, &destination, false)
            .await
            .unwrap();
        assert_eq!(tokio::fs::read(&destination).await.unwrap(), b"first");

        let temporary = attachment_staging_file(&destination).unwrap();
        std::fs::write(temporary.path(), b"must not replace").unwrap();
        assert!(
            commit_attachment(temporary, &destination, false)
                .await
                .is_err()
        );
        assert_eq!(tokio::fs::read(&destination).await.unwrap(), b"first");

        #[cfg(unix)]
        {
            let mut permissions = tokio::fs::metadata(&destination)
                .await
                .unwrap()
                .permissions();
            permissions.set_readonly(true);
            tokio::fs::set_permissions(&destination, permissions)
                .await
                .unwrap();
        }
        let temporary = attachment_staging_file(&destination).unwrap();
        std::fs::write(temporary.path(), b"replacement").unwrap();
        commit_attachment(temporary, &destination, true)
            .await
            .unwrap();
        #[cfg(unix)]
        assert!(
            tokio::fs::metadata(&destination)
                .await
                .unwrap()
                .permissions()
                .readonly()
        );
        assert_eq!(tokio::fs::read(&destination).await.unwrap(), b"replacement");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bounded_process_output_collects_both_streams() {
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "printf stdout; printf stderr >&2"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let child = command.spawn().unwrap();
        let (status, stdout, stderr) = collect_bounded_output(child, 64, Duration::from_secs(5))
            .await
            .unwrap();
        assert!(status.success());
        assert_eq!(stdout, b"stdout");
        assert_eq!(stderr, b"stderr");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bounded_process_output_fails_closed_on_output_overflow() {
        let mut command = Command::new("/bin/sh");
        command
            .args([
                "-c",
                "i=0; while [ $i -lt 512 ]; do printf 0123456789abcdef; i=$((i+1)); done",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let child = command.spawn().unwrap();
        let error = collect_bounded_output(child, 1024, Duration::from_secs(5))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("MAIL_OUTPUT_LIMIT"));
    }

    #[tokio::test]
    async fn chooses_unique_attachment_destination_without_overwriting() {
        let temp = tempfile::tempdir().unwrap();
        let destination = temp.path().join("invoice.pdf");
        tokio::fs::write(&destination, b"original").await.unwrap();
        tokio::fs::write(temp.path().join("invoice (1).pdf"), b"first")
            .await
            .unwrap();
        assert_eq!(
            unique_destination(&destination),
            temp.path().join("invoice (2).pdf")
        );
        assert_eq!(
            unique_destination(&temp.path().join("new.pdf")),
            temp.path().join("new.pdf")
        );
    }

    #[test]
    fn validates_mailbox_scopes() {
        for scope in ["inbox", "trash", "junk", "sent", "drafts"] {
            assert!(validate_mailbox_scope(scope).is_ok());
        }
        assert!(validate_mailbox_scope("all").is_err());
        assert!(validate_mailbox_scope("INBOX").is_err());
    }

    #[test]
    fn validates_explicit_sender_addresses() {
        for sender in [
            "office@example.com",
            "billing+athens@example.co.uk",
            "o'connor@example.com",
        ] {
            assert!(validate_sender(sender).is_ok());
        }
        for sender in [
            "",
            "office",
            "@example.com",
            "office@example",
            "office@@example.com",
            ".office@example.com",
            "office.@example.com",
            "of..fice@example.com",
            "office@example..com",
            "office@-example.com",
            "office@example-.com",
            "office@exam_ple.com",
            "office@παράδειγμα.gr",
            "office @example.com",
            "office@example.com\nBcc: attacker@example.com",
        ] {
            assert!(validate_sender(sender).is_err(), "accepted {sender:?}");
        }
    }

    #[test]
    fn enforces_send_semantic_limits_without_relying_on_the_tool_schema() {
        let attachment = PathBuf::from("/tmp/report.pdf");
        validate_send_request(
            "client@example.com",
            "Monthly report",
            "Hello,\n\nPlease find the report attached.",
            std::slice::from_ref(&attachment),
        )
        .unwrap();

        let error = validate_send_request(
            "first@example.com,second@example.com",
            "Monthly report",
            "Body",
            &[],
        )
        .unwrap_err();
        assert!(error.to_string().contains("one complete email address"));

        let error = validate_send_request("client@example.com", "", "Body", &[]).unwrap_err();
        assert!(error.to_string().contains("non-empty subject"));

        let error = validate_send_request(
            "client@example.com",
            &"s".repeat(MAX_MAIL_SUBJECT_BYTES + 1),
            "Body",
            &[],
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("shorten it to 512 bytes or fewer")
        );

        let error = validate_send_request(
            "client@example.com",
            "Report\nBcc: attacker@example.com",
            "Body",
            &[],
        )
        .unwrap_err();
        assert!(error.to_string().contains("unsupported control characters"));

        let error = validate_send_request(
            "client@example.com",
            "Report",
            &"b".repeat(MAX_MAIL_BODY_BYTES + 1),
            &[],
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("shorten it to 524288 bytes or fewer")
        );

        let error = validate_send_request("client@example.com", "Report", "body\0with NUL", &[])
            .unwrap_err();
        assert!(error.to_string().contains("unsupported control characters"));

        let too_many = (0..=MAX_MAIL_ATTACHMENTS)
            .map(|index| PathBuf::from(format!("/tmp/report-{index}.pdf")))
            .collect::<Vec<_>>();
        let error =
            validate_send_request("client@example.com", "Report", "Body", &too_many).unwrap_err();
        assert!(error.to_string().contains("at most 8 attachments"));

        let long_path = PathBuf::from(format!(
            "/tmp/{}",
            "x".repeat(MAX_MAIL_ATTACHMENT_PATH_BYTES)
        ));
        let error = validate_send_request("client@example.com", "Report", "Body", &[long_path])
            .unwrap_err();
        assert!(error.to_string().contains("attachment path"));
        assert!(error.to_string().contains("4096 bytes or fewer"));
    }

    #[tokio::test]
    async fn rejects_invalid_search_inputs_and_message_ids_before_opening_mail() {
        let error = search(&"q".repeat(MAX_MAIL_QUERY_BYTES + 1), "inbox", 10)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("1024 bytes or fewer"));

        let error = search("invoice\nsubject", "inbox", 10).await.unwrap_err();
        assert!(error.to_string().contains("unsupported control characters"));

        for limit in [0, 101] {
            let error = search("invoice", "inbox", limit).await.unwrap_err();
            assert!(error.to_string().contains("between 1 and 100"));
        }

        let error = recent_attachments("invoice", "pdf", "inbox", 21, "")
            .await
            .unwrap_err();
        assert!(error.to_string().contains("between 1 and 20"));

        let error = read(0, "inbox").await.unwrap_err();
        assert!(
            error
                .to_string()
                .contains("use an ID returned by a mail search")
        );
        let error = list_attachments(0, "inbox").await.unwrap_err();
        assert!(
            error
                .to_string()
                .contains("use an ID returned by a mail search")
        );
    }

    #[test]
    fn normalizes_configured_sender_and_rejects_missing_values() {
        assert_eq!(
            normalize_configured_sender(Some("  office@example.com\n")).unwrap(),
            "office@example.com"
        );
        assert!(normalize_configured_sender(None).is_err());
        assert!(normalize_configured_sender(Some("   ")).is_err());
    }

    #[tokio::test]
    #[ignore = "requires an enabled Apple Mail account whose address equals FINN_MAIL_SENDER"]
    async fn resolves_live_configured_sender_without_creating_a_message() {
        let configured = configured_sender().unwrap();
        let resolved = resolve_sender(&configured).await.unwrap();
        assert!(resolved.eq_ignore_ascii_case(&configured));
    }

    #[test]
    fn validates_recent_attachment_extensions() {
        for extension in ["any", "pdf", "docx", "xlsx", "csv", "png", "jpg", "jpeg"] {
            assert!(validate_attachment_extension(extension).is_ok());
        }
        assert!(validate_attachment_extension("PDF").is_err());
        assert!(validate_attachment_extension("zip").is_err());
    }

    #[test]
    fn recognizes_invoice_queries_in_english_and_greek() {
        for query in [
            "invoice",
            "latest invoices",
            "τιμολόγια",
            "ΑΠΥ",
            "αποδείξεις",
        ] {
            assert!(invoice_like_query(query));
        }
        assert!(!invoice_like_query("project report"));
    }

    #[test]
    fn validates_optional_after_dates() {
        assert_eq!(parse_after_date("").unwrap(), None);
        assert_eq!(parse_after_date("2026-01-01").unwrap(), Some((2026, 1, 1)));
        assert_eq!(parse_after_date("2024-02-29").unwrap(), Some((2024, 2, 29)));
        for invalid in ["01/01/2026", "2026-02-29", "2026-13-01", "2026-01-00"] {
            assert!(parse_after_date(invalid).is_err());
        }
    }

    #[tokio::test]
    #[ignore = "requires a configured Apple Mail account and Automation permission"]
    async fn finds_recent_pdf_attachments_in_live_mail() {
        let result = recent_attachments("τιμολόγια", "pdf", "inbox", 5, "")
            .await
            .unwrap();
        assert!(result.contains("query_match\tmessage_id\tsender\tsubject\tdate"));
    }

    #[tokio::test]
    #[ignore = "requires a configured Apple Mail account and Automation permission"]
    async fn reads_and_lists_a_recent_live_message_by_id() {
        let recent = recent_attachments("", "pdf", "inbox", 1, "").await.unwrap();
        let row = recent
            .lines()
            .find(|line| line.starts_with("true\t") || line.starts_with("false\t"))
            .expect("expected a recent PDF attachment row");
        let message_id = row
            .split('\t')
            .nth(1)
            .expect("expected message ID")
            .parse::<u64>()
            .expect("message ID should be numeric");

        let message = read(message_id, "inbox").await.unwrap();
        assert!(message.starts_with("from: "));
        let attachments = list_attachments(message_id, "inbox").await.unwrap();
        assert!(attachments.starts_with("index\tname\tsize_bytes\tdownloaded"));
    }

    #[tokio::test]
    #[ignore = "requires a configured Apple Mail account and Automation permission"]
    async fn searches_live_pdf_attachments_by_sender_and_cutoff_date() {
        let result = recent_attachments("sender@example.com", "pdf", "inbox", 20, "2026-01-01")
            .await
            .unwrap();
        assert!(result.starts_with("mailbox:"), "expected matching PDFs");
    }

    #[tokio::test]
    #[ignore = "requires Apple Mail Automation and writes one temporary Desktop attachment"]
    async fn saves_a_live_attachment_through_visible_staging_path() {
        let recent = recent_attachments("", "pdf", "inbox", 1, "").await.unwrap();
        let row = recent
            .lines()
            .find(|line| line.starts_with("true\t") || line.starts_with("false\t"))
            .expect("expected a recent PDF attachment row");
        let fields = row.split('\t').collect::<Vec<_>>();
        let message_id = fields[1].parse::<u64>().unwrap();
        let attachment_index = fields[5].parse::<usize>().unwrap();
        let home = PathBuf::from(env::var("HOME").unwrap());
        let smoke_dir = home.join("Desktop").join(format!(
            "FinnMailSaveSmoke-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs()
        ));
        tokio::fs::create_dir(&smoke_dir).await.unwrap();
        let destination = smoke_dir.join("attachment-smoke-test.pdf");

        let result =
            save_attachment(message_id, "inbox", attachment_index, &destination, false).await;
        let _ = tokio::fs::remove_file(&destination).await;
        let _ = tokio::fs::remove_dir(&smoke_dir).await;
        assert!(result.is_ok(), "{result:?}");
    }
}
