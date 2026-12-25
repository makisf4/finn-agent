use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;

use anyhow::{Context, Result, bail};
use docx_rs::{Docx, Paragraph, Run};
use quick_xml::events::{BytesRef, BytesText, Event};
use quick_xml::{Reader, Writer};
use zip::ZipWriter;
use zip::read::ZipArchive;
use zip::write::SimpleFileOptions;

use super::{
    ArtifactRevision, clipped, commit_output, commit_revision_bound_output, ensure_input_file,
    extension, prepare_output, prepare_revision_bound_output,
};

const MAX_DOCUMENT_TITLE_BYTES: usize = 8 * 1024;
const MAX_DOCUMENT_CONTENT_BYTES: usize = 4 * 1024 * 1024;
const MAX_DOCUMENT_FIND_BYTES: usize = 64 * 1024;
const MAX_DOCUMENT_REPLACEMENT_BYTES: usize = 1024 * 1024;
const MAX_DOCUMENT_OUTPUT_BYTES: usize = 100 * 1024 * 1024;
const XML_SPACE_ATTRIBUTE_OVERHEAD: usize = 32;

pub fn read_artifact(path: &Path, max_chars: usize) -> Result<String> {
    ensure_input_file(path)?;
    let ext = extension(path)?;
    let content = match ext.as_str() {
        "txt" | "md" | "csv" | "tsv" | "json" | "xml" | "html" | "css" | "js" | "rs" | "py" => {
            std::fs::read_to_string(path)
                .with_context(|| format!("cannot read UTF-8 text from {}", path.display()))?
        }
        "docx" => extract_docx_text(path)?,
        "xlsx" => super::spreadsheet::read_spreadsheet(path, max_chars)?,
        "pdf" => super::pdf::read_pdf(path)?,
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "tif" | "tiff" => {
            super::images::inspect_image(path)?
        }
        _ => bail!("unsupported artifact type '.{ext}'"),
    };
    Ok(clipped(content, max_chars))
}

pub fn create_document(path: &Path, title: &str, content: &str, overwrite: bool) -> Result<String> {
    validate_document_create(title, content)?;
    let ext = extension(path)?;
    let temporary = prepare_output(path, overwrite)?;
    let result = match ext.as_str() {
        "txt" => std::fs::write(&temporary, content)
            .with_context(|| format!("cannot write {}", temporary.display())),
        "docx" => create_docx(&temporary, title, content),
        _ => bail!("document_create supports only .txt and .docx outputs"),
    };
    if let Err(error) = result {
        let _ = std::fs::remove_file(&temporary);
        return Err(error);
    }
    if overwrite {
        commit_output(&temporary, path)?;
    } else {
        // Publish create-new documents atomically, even if a different
        // process creates the destination while we are writing the stage.
        tempfile::TempPath::try_from_path(temporary)?
            .persist_noclobber(path)
            .with_context(|| format!("cannot publish new document {}", path.display()))?;
    }
    let size = std::fs::metadata(path)?.len();
    Ok(format!(
        "status: complete\npath: {}\ntype: {ext}\nbytes: {size}",
        path.display()
    ))
}

pub fn replace_document_text(
    input: &Path,
    output: &Path,
    find: &str,
    replacement: &str,
    overwrite: bool,
    expected_input_revision: Option<&ArtifactRevision>,
    expected_output_revision: Option<&ArtifactRevision>,
) -> Result<String> {
    validate_replacement_arguments(find, replacement)?;
    verify_revisions(expected_input_revision, expected_output_revision)?;
    ensure_input_file(input)?;
    let input_ext = extension(input)?;
    if extension(output)? != input_ext {
        bail!("replacement output must use the same extension as the input");
    }
    let temporary = prepare_revision_bound_output(output, overwrite, expected_output_revision)?;
    let count = match input_ext.as_str() {
        "txt" => {
            let source = std::fs::read_to_string(input)
                .with_context(|| format!("cannot read UTF-8 text from {}", input.display()))?;
            let count = source.matches(find).count();
            if count == 0 {
                bail!("text was not found; no output was written");
            }
            validate_replacement_projection(source.len(), count, find, replacement)?;
            std::fs::write(&temporary, source.replace(find, replacement))?;
            count
        }
        "docx" => replace_docx_text(input, &temporary, find, replacement)?,
        _ => bail!("document_replace_text supports only .txt and .docx files"),
    };
    if let Err(error) = expected_input_revision.map_or(Ok(()), ArtifactRevision::verify) {
        let _ = std::fs::remove_file(&temporary);
        return Err(error);
    }
    commit_revision_bound_output(&temporary, output, expected_output_revision)?;
    Ok(format!(
        "status: complete\npath: {}\nreplacements: {count}",
        output.display()
    ))
}

/// Validates and counts a TXT/DOCX replacement without creating an output.
pub fn preview_document_replace_text(
    input: &Path,
    output: &Path,
    find: &str,
    replacement: &str,
    overwrite: bool,
) -> Result<String> {
    validate_replacement_arguments(find, replacement)?;
    ensure_input_file(input)?;
    let input_ext = extension(input)?;
    if extension(output)? != input_ext {
        bail!("replacement output must use the same extension as the input");
    }
    // Validate the destination policy and parent without creating the
    // temporary path returned by prepare_output.
    let _ = prepare_output(output, overwrite)?;
    let count = match input_ext.as_str() {
        "txt" => {
            let source = std::fs::read_to_string(input)
                .with_context(|| format!("cannot read UTF-8 text from {}", input.display()))?;
            let count = source.matches(find).count();
            validate_replacement_projection(source.len(), count, find, replacement)?;
            count
        }
        "docx" => count_docx_replacements(input, find, replacement)?,
        _ => bail!("document_replace_text supports only .txt and .docx files"),
    };
    if count == 0 {
        bail!("text was not found; no output would be written");
    }
    Ok(serde_json::to_string(&serde_json::json!({
        "schema_version": 1,
        "status": "preview",
        "operation": "document_replace_text",
        "input_path": input.to_string_lossy(),
        "output_path": output.to_string_lossy(),
        "type": input_ext,
        "replacements": count,
        "would_overwrite": output.exists(),
    }))?)
}

fn validate_document_create(title: &str, content: &str) -> Result<()> {
    validate_text_limit("document title", title, MAX_DOCUMENT_TITLE_BYTES)?;
    validate_text_limit("document content", content, MAX_DOCUMENT_CONTENT_BYTES)
}

fn validate_replacement_arguments(find: &str, replacement: &str) -> Result<()> {
    if find.is_empty() {
        bail!("find text must not be empty");
    }
    validate_text_limit("find text", find, MAX_DOCUMENT_FIND_BYTES)?;
    validate_text_limit(
        "replacement text",
        replacement,
        MAX_DOCUMENT_REPLACEMENT_BYTES,
    )
}

fn validate_text_limit(field: &str, value: &str, maximum: usize) -> Result<()> {
    if value.len() > maximum {
        bail!(
            "{field} is {} bytes; shorten it to {maximum} bytes or fewer",
            value.len()
        );
    }
    Ok(())
}

fn validate_replacement_projection(
    source_bytes: usize,
    count: usize,
    find: &str,
    replacement: &str,
) -> Result<usize> {
    let removed = count
        .checked_mul(find.len())
        .context("document replacement size overflow while counting removed text")?;
    let inserted = count
        .checked_mul(replacement.len())
        .context("document replacement size overflow while counting inserted text")?;
    let projected = source_bytes
        .checked_sub(removed)
        .and_then(|remaining| remaining.checked_add(inserted))
        .context("document replacement size overflow while calculating output")?;
    if projected > MAX_DOCUMENT_OUTPUT_BYTES {
        bail!(
            "document replacement would produce {projected} bytes; reduce the number or size of replacements to stay within the {MAX_DOCUMENT_OUTPUT_BYTES}-byte output limit"
        );
    }
    Ok(projected)
}

fn verify_revisions(
    input: Option<&ArtifactRevision>,
    output: Option<&ArtifactRevision>,
) -> Result<()> {
    if let Some(revision) = input {
        revision.verify()?;
    }
    if let Some(revision) = output
        && input != Some(revision)
    {
        revision.verify()?;
    }
    Ok(())
}

fn count_docx_replacements(input: &Path, find: &str, replacement: &str) -> Result<usize> {
    let source = File::open(input)?;
    let mut archive = ZipArchive::new(source).context("invalid DOCX ZIP package")?;
    let mut document = archive
        .by_name("word/document.xml")
        .context("DOCX is missing word/document.xml")?;
    let mut xml = String::new();
    document.read_to_string(&mut xml)?;
    let (_, count) = replace_xml_text_nodes(&xml, find, replacement)?;
    Ok(count)
}

fn create_docx(path: &Path, title: &str, content: &str) -> Result<()> {
    let mut document = Docx::new();
    if !title.trim().is_empty() {
        let title_run = Run::new()
            .add_text(title.trim())
            .bold()
            .size(32)
            .color("1F4E78");
        document = document.add_paragraph(Paragraph::new().add_run(title_run));
    }
    for paragraph in content.split("\n\n") {
        let text = paragraph.lines().collect::<Vec<_>>().join(" ");
        document = document
            .add_paragraph(Paragraph::new().add_run(Run::new().add_text(text.trim()).size(22)));
    }
    let file = File::create(path)?;
    document
        .build()
        .pack(file)
        .context("cannot serialize DOCX package")
}

fn extract_docx_text(path: &Path) -> Result<String> {
    let file = File::open(path)?;
    let mut archive = ZipArchive::new(file).context("invalid DOCX ZIP package")?;
    let mut document = archive
        .by_name("word/document.xml")
        .context("DOCX is missing word/document.xml")?;
    let mut xml = String::new();
    document.read_to_string(&mut xml)?;

    let mut reader = Reader::from_str(&xml);
    reader.config_mut().trim_text(false);
    let mut output = String::new();
    let mut in_text = false;
    loop {
        match reader.read_event()? {
            Event::Start(event) => {
                in_text = event.local_name().as_ref() == b"t";
            }
            Event::Text(event) if in_text => {
                let decoded = event.decode()?;
                output.push_str(&decoded);
            }
            Event::GeneralRef(event) if in_text => output.push_str(&reference_text(&event)?),
            Event::End(event) => {
                let name = event.local_name();
                if name.as_ref() == b"t" {
                    in_text = false;
                } else if name.as_ref() == b"tc" {
                    output.push('\t');
                } else if name.as_ref() == b"p" || name.as_ref() == b"tr" {
                    output.push('\n');
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(output.trim().to_owned())
}

fn replace_docx_text(input: &Path, output: &Path, find: &str, replacement: &str) -> Result<usize> {
    let source = File::open(input)?;
    let mut archive = ZipArchive::new(source).context("invalid DOCX ZIP package")?;
    let destination = File::create(output)?;
    let mut writer = ZipWriter::new(destination);
    let mut replacements = 0_usize;

    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        let name = entry.name()?.into_owned();
        let options = SimpleFileOptions::default()
            .compression_method(entry.compression())
            .unix_permissions(entry.unix_mode().unwrap_or(0o644));
        if entry.is_dir() {
            writer.add_directory(name, options)?;
            continue;
        }
        writer.start_file(name.clone(), options)?;
        if name == "word/document.xml" {
            let mut xml = String::new();
            entry.read_to_string(&mut xml)?;
            let (updated, count) = replace_xml_text_nodes(&xml, find, replacement)?;
            replacements += count;
            writer.write_all(&updated)?;
        } else {
            std::io::copy(&mut entry, &mut writer)?;
        }
    }
    writer.finish()?;
    if replacements == 0 {
        let _ = std::fs::remove_file(output);
        bail!("text was not found in contiguous DOCX body text; no output was written");
    }
    Ok(replacements)
}

struct TextNode {
    start_event: usize,
    end_event: usize,
    text: String,
}

/// Match visible body text across adjacent formatting runs. Replacement text
/// takes the first matched run's formatting; untouched prefixes/suffixes and
/// every non-text package part retain their original structure.
fn replace_xml_text_nodes(xml: &str, find: &str, replacement: &str) -> Result<(Vec<u8>, usize)> {
    if find.is_empty() {
        bail!("find text must not be empty");
    }
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut events = Vec::new();
    loop {
        let event = reader.read_event()?.into_owned();
        if matches!(event, Event::Eof) {
            break;
        }
        events.push(event);
    }
    let mut group = Vec::new();
    let mut active: Option<(usize, String)> = None;
    let mut changes = std::collections::BTreeMap::new();
    let mut count = 0;
    let mut projected_output_bytes = xml.len();
    for (index, event) in events.iter().enumerate() {
        let boundary = match event {
            Event::Start(tag) | Event::Empty(tag) => text_boundary(tag.local_name().as_ref()),
            Event::End(tag) => text_boundary(tag.local_name().as_ref()),
            _ => false,
        };
        if boundary {
            count += replace_text_group(
                &mut group,
                find,
                replacement,
                &mut changes,
                &mut projected_output_bytes,
            )?;
        }
        match event {
            Event::Start(tag) if tag.local_name().as_ref() == b"t" => {
                if active.is_some() {
                    bail!("nested DOCX text nodes are unsupported");
                }
                active = Some((index, String::new()));
            }
            Event::Text(text) => {
                if let Some((_, value)) = &mut active {
                    value.push_str(&text.decode()?);
                }
            }
            Event::GeneralRef(reference) => {
                if let Some((_, value)) = &mut active {
                    value.push_str(&reference_text(reference)?);
                }
            }
            Event::End(tag) if tag.local_name().as_ref() == b"t" => {
                let (start_event, text) =
                    active.take().context("unmatched DOCX text closing tag")?;
                group.push(TextNode {
                    start_event,
                    end_event: index,
                    text,
                });
            }
            _ => {}
        }
    }
    count += replace_text_group(
        &mut group,
        find,
        replacement,
        &mut changes,
        &mut projected_output_bytes,
    )?;
    let mut writer = Writer::new(Vec::with_capacity(xml.len()));
    let mut index = 0;
    while index < events.len() {
        if let Some((end, text)) = changes.get(&index) {
            let Event::Start(mut start) = events[index].clone() else {
                unreachable!()
            };
            let attributes = start
                .attributes()
                .map(|attribute| {
                    let attribute = attribute?;
                    Ok((
                        attribute.key.as_ref().to_vec(),
                        attribute.value.into_owned(),
                    ))
                })
                .collect::<Result<Vec<_>, quick_xml::events::attributes::AttrError>>()?;
            start.clear_attributes();
            for (key, value) in attributes {
                if key != b"xml:space" {
                    start.push_attribute((key.as_slice(), value.as_slice()));
                }
            }
            start.push_attribute(("xml:space", "preserve"));
            writer.write_event(Event::Start(start))?;
            writer.write_event(Event::Text(BytesText::new(text)))?;
            writer.write_event(events[*end].clone())?;
            index = end + 1;
        } else {
            writer.write_event(events[index].clone())?;
            index += 1;
        }
    }
    Ok((writer.into_inner(), count))
}

fn text_boundary(name: &[u8]) -> bool {
    matches!(
        name,
        b"p" | b"tc"
            | b"tr"
            | b"tab"
            | b"br"
            | b"cr"
            | b"fldChar"
            | b"instrText"
            | b"drawing"
            | b"pict"
            | b"delText"
            | b"ins"
            | b"del"
            | b"hyperlink"
            | b"oMath"
            | b"oMathPara"
    )
}

fn replace_text_group(
    nodes: &mut Vec<TextNode>,
    find: &str,
    replacement: &str,
    changes: &mut std::collections::BTreeMap<usize, (usize, String)>,
    projected_output_bytes: &mut usize,
) -> Result<usize> {
    let mut visible = String::new();
    let mut ranges = Vec::new();
    for node in nodes.iter() {
        let start = visible.len();
        visible.push_str(&node.text);
        ranges.push(start..visible.len());
    }
    let group_count = visible.match_indices(find).count();
    if group_count == 0 {
        nodes.clear();
        return Ok(0);
    }
    update_xml_replacement_projection(
        projected_output_bytes,
        group_count,
        nodes.len(),
        find,
        replacement,
    )?;
    let mut count = 0;
    let mut modified = vec![false; nodes.len()];
    let mut output = vec![String::new(); nodes.len()];
    let mut cursors = vec![0; nodes.len()];
    let mut index = 0;
    // Walk non-overlapping matches and their affected nodes once. Original byte
    // offsets stay valid for Unicode text and adjacent matches in one run.
    for (start, _) in visible.match_indices(find) {
        let end = start + find.len();
        count += 1;
        while index < ranges.len() && ranges[index].end <= start {
            index += 1;
        }
        let mut affected = index;
        while affected < ranges.len() && ranges[affected].start < end {
            let range = &ranges[affected];
            let left = start.saturating_sub(range.start);
            let right = (end - range.start).min(range.len());
            output[affected].push_str(&nodes[affected].text[cursors[affected]..left]);
            if range.contains(&start) {
                output[affected].push_str(replacement);
            }
            cursors[affected] = right;
            modified[affected] = true;
            affected += 1;
        }
    }
    for (index, node) in nodes.drain(..).enumerate() {
        if modified[index] {
            output[index].push_str(&node.text[cursors[index]..]);
            changes.insert(
                node.start_event,
                (node.end_event, std::mem::take(&mut output[index])),
            );
        }
    }
    Ok(count)
}

fn update_xml_replacement_projection(
    projected: &mut usize,
    count: usize,
    text_nodes: usize,
    find: &str,
    replacement: &str,
) -> Result<()> {
    let removed = count
        .checked_mul(find.len())
        .context("DOCX replacement size overflow while counting removed text")?;
    let escaped_replacement = escaped_xml_text_bytes(replacement)?;
    let inserted = count
        .checked_mul(escaped_replacement)
        .context("DOCX replacement size overflow while counting inserted text")?;
    // The writer adds xml:space="preserve" to changed text nodes. Counting
    // every node in a matching group is a conservative upper bound that keeps
    // the check ahead of any replacement-string or rewritten-XML allocation.
    let attribute_overhead = text_nodes
        .checked_mul(XML_SPACE_ATTRIBUTE_OVERHEAD)
        .context("DOCX replacement size overflow while counting XML attributes")?;
    *projected = projected
        .checked_sub(removed)
        .and_then(|value| value.checked_add(inserted))
        .and_then(|value| value.checked_add(attribute_overhead))
        .context("DOCX replacement size overflow while calculating output")?;
    if *projected > MAX_DOCUMENT_OUTPUT_BYTES {
        bail!(
            "document replacement would produce more than {MAX_DOCUMENT_OUTPUT_BYTES} bytes of DOCX XML; reduce the number or size of replacements"
        );
    }
    Ok(())
}

fn escaped_xml_text_bytes(value: &str) -> Result<usize> {
    value.chars().try_fold(0_usize, |total, character| {
        let encoded = match character {
            '&' => 5,
            '<' | '>' => 4,
            '"' | '\'' => 6,
            other => other.len_utf8(),
        };
        total
            .checked_add(encoded)
            .context("DOCX replacement size overflow while escaping XML")
    })
}

fn reference_text(reference: &BytesRef<'_>) -> Result<String> {
    if let Some(character) = reference.resolve_char_ref()? {
        return Ok(character.to_string());
    }
    let name = reference.decode()?;
    match name.as_ref() {
        "amp" => Ok("&".to_owned()),
        "lt" => Ok("<".to_owned()),
        "gt" => Ok(">".to_owned()),
        "quot" => Ok("\"".to_owned()),
        "apos" => Ok("'".to_owned()),
        _ => bail!("unsupported XML entity reference: &{name};"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_reads_and_replaces_txt_and_docx() {
        let temp = tempfile::tempdir().unwrap();
        let txt = temp.path().join("note.txt");
        create_document(&txt, "", "Hello Finn", false).unwrap();
        assert_eq!(read_artifact(&txt, 100).unwrap(), "Hello Finn");
        replace_document_text(&txt, &txt, "Finn", "World", true, None, None).unwrap();
        assert_eq!(read_artifact(&txt, 100).unwrap(), "Hello World");

        let docx = temp.path().join("report.docx");
        let edited = temp.path().join("report-edited.docx");
        create_document(
            &docx,
            "Quarterly Report",
            "Revenue grew.\n\nNext steps.",
            false,
        )
        .unwrap();
        let extracted = read_artifact(&docx, 1_000).unwrap();
        assert!(extracted.contains("Quarterly Report"));
        assert!(extracted.contains("Revenue grew."));

        replace_document_text(&docx, &edited, "Revenue", "Profit", false, None, None).unwrap();
        assert!(
            read_artifact(&edited, 1_000)
                .unwrap()
                .contains("Profit grew.")
        );
    }

    #[test]
    fn previews_docx_replacement_without_writing_output() {
        let temp = tempfile::tempdir().unwrap();
        let input = temp.path().join("report.docx");
        let output = temp.path().join("edited.docx");
        create_document(&input, "Report", "ACME and ACME", false).unwrap();

        let preview =
            preview_document_replace_text(&input, &output, "ACME", "NOVA", false).unwrap();
        let preview: serde_json::Value = serde_json::from_str(&preview).unwrap();
        assert_eq!(preview["status"], "preview");
        assert_eq!(preview["replacements"], 2);
        assert!(!output.exists());
    }

    #[test]
    fn document_handlers_reject_oversized_create_and_replace_inputs() {
        let temp = tempfile::tempdir().unwrap();
        let oversized_title = temp.path().join("title.docx");
        let error = create_document(
            &oversized_title,
            &"t".repeat(MAX_DOCUMENT_TITLE_BYTES + 1),
            "Body",
            false,
        )
        .unwrap_err();
        assert!(error.to_string().contains("document title"));
        assert!(error.to_string().contains("8192 bytes or fewer"));
        assert!(!oversized_title.exists());

        let oversized_content = temp.path().join("content.txt");
        let error = create_document(
            &oversized_content,
            "",
            &"c".repeat(MAX_DOCUMENT_CONTENT_BYTES + 1),
            false,
        )
        .unwrap_err();
        assert!(error.to_string().contains("document content"));
        assert!(error.to_string().contains("4194304 bytes or fewer"));
        assert!(!oversized_content.exists());

        let input = temp.path().join("source.txt");
        let output = temp.path().join("output.txt");
        std::fs::write(&input, "small source").unwrap();
        let error = preview_document_replace_text(
            &input,
            &output,
            &"f".repeat(MAX_DOCUMENT_FIND_BYTES + 1),
            "replacement",
            false,
        )
        .unwrap_err();
        assert!(error.to_string().contains("find text"));
        assert!(error.to_string().contains("65536 bytes or fewer"));

        let error = preview_document_replace_text(
            &input,
            &output,
            "source",
            &"r".repeat(MAX_DOCUMENT_REPLACEMENT_BYTES + 1),
            false,
        )
        .unwrap_err();
        assert!(error.to_string().contains("replacement text"));
        assert!(error.to_string().contains("1048576 bytes or fewer"));
        let error = replace_document_text(
            &input,
            &output,
            "source",
            &"r".repeat(MAX_DOCUMENT_REPLACEMENT_BYTES + 1),
            false,
            None,
            None,
        )
        .unwrap_err();
        assert!(error.to_string().contains("replacement text"));
        assert!(!output.exists());
    }

    #[test]
    fn replacement_projection_blocks_txt_and_docx_amplification_before_writing() {
        let temp = tempfile::tempdir().unwrap();
        let repeated = "x".repeat(MAX_DOCUMENT_OUTPUT_BYTES / MAX_DOCUMENT_REPLACEMENT_BYTES + 1);
        let replacement = "r".repeat(MAX_DOCUMENT_REPLACEMENT_BYTES);

        let txt = temp.path().join("source.txt");
        let txt_output = temp.path().join("output.txt");
        std::fs::write(&txt, &repeated).unwrap();
        let error =
            preview_document_replace_text(&txt, &txt_output, "x", &replacement, false).unwrap_err();
        assert!(error.to_string().contains("would produce"));
        assert!(error.to_string().contains("output limit"));
        let error = replace_document_text(&txt, &txt_output, "x", &replacement, false, None, None)
            .unwrap_err();
        assert!(error.to_string().contains("would produce"));
        assert!(!txt_output.exists());

        let docx = temp.path().join("source.docx");
        let docx_output = temp.path().join("output.docx");
        create_document(&docx, "", &repeated, false).unwrap();
        let error = preview_document_replace_text(&docx, &docx_output, "x", &replacement, false)
            .unwrap_err();
        assert!(error.to_string().contains("DOCX XML"));
        assert!(!docx_output.exists());
    }

    #[test]
    fn replaces_visible_text_across_formatted_runs() {
        let xml = r#"<w:p xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:r><w:rPr><w:b/></w:rPr><w:t>Before AC</w:t></w:r><w:r><w:rPr><w:i/></w:rPr><w:t>ME after</w:t></w:r></w:p>"#;
        let (updated, count) = replace_xml_text_nodes(xml, "ACME", "NOVA").unwrap();
        let updated = String::from_utf8(updated).unwrap();
        assert_eq!(count, 1);
        assert!(updated.contains("Before NOVA"));
        assert!(updated.contains(" after"));
        assert!(updated.contains("<w:b/>") && updated.contains("<w:i/>"));
    }

    #[test]
    fn cross_run_replacement_handles_unicode_adjacent_matches_and_entities() {
        let xml = r#"<w:p xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:r><w:t>πΑ</w:t></w:r><w:r><w:t>ΒΑΒ&amp; τέλος</w:t></w:r></w:p>"#;
        let (updated, count) = replace_xml_text_nodes(xml, "ΑΒ", "& Ν").unwrap();
        assert_eq!(count, 2);
        let updated = String::from_utf8(updated).unwrap();
        assert!(updated.contains("π&amp; Ν"));
        assert!(updated.contains("&amp; Ν&amp; τέλος"));
        let xml = r#"<w:p><w:r><w:t>a</w:t></w:r><w:r><w:t>aaaa</w:t></w:r></w:p>"#;
        let (updated, count) = replace_xml_text_nodes(xml, "aa", "X").unwrap();
        assert_eq!(count, 2);
        assert!(String::from_utf8(updated).unwrap().contains("Xa"));
    }

    #[test]
    fn replacement_does_not_cross_paragraphs_or_breaks() {
        for boundary in [
            "</w:t></w:r></w:p><w:p><w:r><w:t>",
            "</w:t><w:br/><w:t>",
            "</w:t><w:tab/><w:t>",
        ] {
            let xml = format!(
                r#"<w:p xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:r><w:t>AC{boundary}ME</w:t></w:r></w:p>"#
            );
            let (_, count) = replace_xml_text_nodes(&xml, "ACME", "NOVA").unwrap();
            assert_eq!(count, 0);
        }
    }

    #[test]
    fn xml_replacement_escapes_inserted_text() {
        let xml = r#"<w:p xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:r><w:t>A &amp; B</w:t></w:r></w:p>"#;
        let (updated, count) = replace_xml_text_nodes(xml, "A & B", "C < D").unwrap();
        let updated = String::from_utf8(updated).unwrap();
        assert_eq!(count, 1);
        assert!(updated.contains("C &lt; D"));
    }
}
