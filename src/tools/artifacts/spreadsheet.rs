use std::collections::HashSet;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use umya_spreadsheet::{Workbook, Worksheet, new_file_empty_worksheet, reader, writer};

use super::{
    ArtifactRevision, clipped, commit_revision_bound_output, ensure_input_file, extension,
    prepare_revision_bound_output,
};

const MAX_SPREADSHEET_UPDATES: usize = 500;
const MAX_CELL_VALUE_CHARS: usize = 100_000;
const MAX_TOTAL_UPDATE_CHARS: usize = 1_000_000;

#[derive(Clone, Debug)]
enum CellValue {
    Text(String),
    Number(f64),
    Boolean(bool),
    Formula(String),
}

#[derive(Clone, Debug)]
struct CellUpdate {
    address: String,
    kind: &'static str,
    value: CellValue,
}

pub fn read_spreadsheet(path: &Path, max_chars: usize) -> Result<String> {
    let book = reader::xlsx::read(path)
        .with_context(|| format!("cannot parse workbook {}", path.display()))?;
    let mut output = format!(
        "type: xlsx\npath: {}\nsheets: {}\n",
        path.display(),
        book.sheet_count()
    );
    for sheet in book.sheet_collection() {
        let (columns, rows) = sheet.highest_column_and_row();
        output.push_str(&format!(
            "\n[sheet: {} rows: {rows} columns: {columns}]\n",
            sheet.name()
        ));
        for row in 1..=rows.min(200) {
            let values = (1..=columns.min(50))
                .map(|column| {
                    let Some(cell) = sheet.cell((column, row)) else {
                        return String::new();
                    };
                    let formula = cell.formula();
                    if formula.is_empty() {
                        cell.formatted_value()
                    } else if cell.raw_value().is_empty() {
                        format!("={formula} [no cached value]")
                    } else {
                        format!("={formula} [cached: {}]", cell.value())
                    }
                })
                .collect::<Vec<_>>();
            output.push_str(&values.join("\t"));
            output.push('\n');
            if output.chars().count() >= max_chars {
                return Ok(clipped(output, max_chars));
            }
        }
    }
    Ok(output)
}

pub fn update_spreadsheet(
    path: &Path,
    sheet_name: &str,
    create_if_missing: bool,
    updates: &[Value],
    expected_revision: Option<&ArtifactRevision>,
) -> Result<String> {
    if let Some(revision) = expected_revision {
        revision.verify()?;
    }
    let updates = parse_updates(updates)?;
    let mut book = load_workbook(path, create_if_missing)?;
    ensure_sheet(&mut book, sheet_name, create_if_missing)?;
    apply_updates(book.sheet_by_name_mut(sheet_name)?, &updates);
    let temporary = prepare_revision_bound_output(path, path.exists(), expected_revision)?;
    if let Err(error) = writer::xlsx::write(&book, &temporary) {
        let _ = std::fs::remove_file(&temporary);
        return Err(error).context("cannot save workbook");
    }
    drop(book);
    publish_verified_spreadsheet(&temporary, path, sheet_name, &updates, expected_revision)
}

fn publish_verified_spreadsheet(
    temporary: &Path,
    destination: &Path,
    sheet_name: &str,
    updates: &[CellUpdate],
    expected_revision: Option<&ArtifactRevision>,
) -> Result<String> {
    let details = verify_written_cells(temporary, sheet_name, updates).map_err(|error| {
        let _ = std::fs::remove_file(temporary);
        anyhow::anyhow!("XLSX_VERIFICATION_FAILED: {error:#}")
    })?;
    commit_revision_bound_output(temporary, destination, expected_revision)?;
    Ok(format!(
        "status: complete\npath: {}\nsheet: {sheet_name}\nupdated_cells: {count}\nverification: passed\nverified_cells: {count}{details}",
        destination.display(),
        count = updates.len()
    ))
}

fn verify_written_cells(path: &Path, sheet_name: &str, updates: &[CellUpdate]) -> Result<String> {
    // Staged workbooks end in .tmp, so ensure_input_file's extension check
    // does not inspect their archive.
    ensure_input_file(path)?;
    super::ensure_safe_archive(path)?;
    let book = reader::xlsx::read(path).context("could not reopen the written workbook")?;
    let sheet = book
        .sheet_by_name(sheet_name)
        .with_context(|| format!("could not read expected worksheet {sheet_name:?}"))?;
    let mut details = String::new();
    let mut formulas = 0;
    for update in updates {
        let cell = sheet.cell(update.address.as_str());
        let matches = match &update.value {
            CellValue::Formula(expected) => {
                let Some(cell) = cell.filter(|cell| cell.formula() == expected) else {
                    let elsewhere = sheet
                        .cells()
                        .into_iter()
                        .find(|other| other.formula() == expected);
                    let location = elsewhere
                        .map(|other| format!("; same formula found at {}", other.coordinate()))
                        .unwrap_or_default();
                    bail!(
                        "{sheet_name}!{} does not contain the expected formula ={}{location}",
                        update.address,
                        clipped(expected.clone(), 160)
                    );
                };
                formulas += 1;
                if formulas <= 8 {
                    let cache = if cell.raw_value().is_empty() {
                        "no cached value".to_owned()
                    } else {
                        format!("cached: {}", clipped(cell.value().into_owned(), 80))
                    };
                    details.push_str(&format!(
                        "\n{}: ={} [{cache}]",
                        update.address,
                        clipped(expected.clone(), 160)
                    ));
                }
                true
            }
            CellValue::Text(value) => cell.is_some_and(|cell| {
                cell.formula().is_empty()
                    && cell.data_type() == "s"
                    && cell.value() == value.as_str()
            }),
            CellValue::Number(value) => cell.is_some_and(|cell| {
                cell.formula().is_empty() && cell.value_number() == Some(*value)
            }),
            CellValue::Boolean(value) => cell.is_some_and(|cell| {
                cell.formula().is_empty()
                    && cell.raw_value() == &umya_spreadsheet::CellRawValue::Bool(*value)
            }),
        };
        if !matches {
            bail!(
                "{sheet_name}!{} does not contain the expected {} value",
                update.address,
                update.kind
            );
        }
    }
    if formulas > 8 {
        details.push_str(&format!("\nadditional verified formulas: {}", formulas - 8));
    }
    Ok(details)
}

/// Validates a proposed workbook update and returns its exact cell-level effect
/// without writing, creating, or replacing any file.
pub fn preview_spreadsheet_updates(
    path: &Path,
    sheet_name: &str,
    create_if_missing: bool,
    updates: &[Value],
) -> Result<String> {
    let workbook_exists = path.exists();
    let updates = parse_updates(updates)?;
    let mut book = load_workbook(path, create_if_missing)?;
    let sheet_exists = book.sheet_by_name(sheet_name).is_ok();
    ensure_sheet(&mut book, sheet_name, create_if_missing)?;

    let before = {
        let sheet = book.sheet_by_name(sheet_name)?;
        updates
            .iter()
            .map(|update| {
                let kind = sheet
                    .cell(update.address.as_str())
                    .map(|cell| cell.data_type().to_owned());
                (cell_state(sheet, &update.address), kind)
            })
            .collect::<Vec<_>>()
    };
    apply_updates(book.sheet_by_name_mut(sheet_name)?, &updates);
    let sheet = book.sheet_by_name(sheet_name)?;
    let changes = updates
        .iter()
        .zip(before)
        .map(|(update, (mut before, before_type))| {
            let mut after = cell_state(sheet, &update.address);
            // Equal displayed text can hide a type change (number 17 -> text "17").
            if before == after {
                let after_type = sheet
                    .cell(update.address.as_str())
                    .map(|cell| cell.data_type());
                if before_type.as_deref() != after_type {
                    before["data_type"] = json!(before_type);
                    after["data_type"] = json!(after_type);
                }
            }
            json!({
                "cell": update.address,
                "kind": update.kind,
                "before": before,
                "after": after,
                "changed": before != after,
            })
        })
        .collect::<Vec<_>>();
    let changed_cells = changes
        .iter()
        .filter(|change| change["changed"] == Value::Bool(true))
        .count();
    Ok(serde_json::to_string(&json!({
        "schema_version": 1,
        "status": "preview",
        "operation": "spreadsheet_update",
        "path": path.to_string_lossy(),
        "workbook_exists": workbook_exists,
        "sheet": sheet_name,
        "sheet_exists": sheet_exists,
        "would_create_workbook": !workbook_exists,
        "would_create_sheet": !sheet_exists,
        "changed_cells": changed_cells,
        "unchanged_cells": changes.len() - changed_cells,
        "updates": changes,
    }))?)
}

fn load_workbook(path: &Path, create_if_missing: bool) -> Result<Workbook> {
    if extension(path)? != "xlsx" {
        bail!("spreadsheet tools require an .xlsx path");
    }
    if path.exists() {
        ensure_input_file(path)?;
        reader::xlsx::read(path)
            .with_context(|| format!("cannot parse workbook {}", path.display()))
    } else if create_if_missing {
        Ok(new_file_empty_worksheet())
    } else {
        bail!("workbook does not exist and create_if_missing is false");
    }
}

fn ensure_sheet(book: &mut Workbook, sheet_name: &str, create_if_missing: bool) -> Result<()> {
    validate_sheet_name(sheet_name)?;
    if book.sheet_by_name(sheet_name).is_err() {
        if create_if_missing {
            book.new_sheet(sheet_name)?;
        } else {
            bail!("worksheet does not exist: {sheet_name}");
        }
    }
    Ok(())
}

fn validate_sheet_name(sheet_name: &str) -> Result<()> {
    let length = sheet_name.chars().count();
    if length == 0 || length > 31 {
        bail!("worksheet name must contain 1 to 31 characters");
    }
    if sheet_name
        .chars()
        .any(|character| matches!(character, '[' | ']' | ':' | '*' | '?' | '/' | '\\'))
    {
        bail!("worksheet name contains a character Excel does not allow");
    }
    Ok(())
}

fn parse_updates(updates: &[Value]) -> Result<Vec<CellUpdate>> {
    if updates.is_empty() {
        bail!("spreadsheet updates must not be empty");
    }
    if updates.len() > MAX_SPREADSHEET_UPDATES {
        bail!(
            "spreadsheet update contains too many cells ({} > {MAX_SPREADSHEET_UPDATES})",
            updates.len()
        );
    }
    let mut parsed = Vec::with_capacity(updates.len());
    let mut addresses = HashSet::with_capacity(updates.len());
    let mut total_value_chars = 0_usize;
    for update in updates {
        let object = update
            .as_object()
            .context("each spreadsheet update must be an object")?;
        if object.len() != 3
            || !["cell", "kind", "value"]
                .iter()
                .all(|key| object.contains_key(*key))
        {
            bail!("each spreadsheet update must contain only cell, kind, and value");
        }
        let address = normalize_cell_address(
            object
                .get("cell")
                .and_then(Value::as_str)
                .context("spreadsheet update is missing string field 'cell'")?,
        )?;
        if !addresses.insert(address.clone()) {
            bail!("spreadsheet update contains duplicate cell address {address}");
        }
        let kind = object
            .get("kind")
            .and_then(Value::as_str)
            .context("spreadsheet update is missing string field 'kind'")?;
        let raw_value = object
            .get("value")
            .and_then(Value::as_str)
            .context("spreadsheet update is missing string field 'value'")?;
        let value_chars = raw_value.chars().count();
        if value_chars > MAX_CELL_VALUE_CHARS {
            bail!("spreadsheet value for {address} exceeds {MAX_CELL_VALUE_CHARS} characters");
        }
        total_value_chars = total_value_chars
            .checked_add(value_chars)
            .context("spreadsheet update size overflow")?;
        if total_value_chars > MAX_TOTAL_UPDATE_CHARS {
            bail!("spreadsheet update values exceed {MAX_TOTAL_UPDATE_CHARS} characters in total");
        }
        let (kind, value) = match kind {
            "text" => ("text", CellValue::Text(raw_value.to_owned())),
            "number" => {
                let value = raw_value
                    .parse::<f64>()
                    .with_context(|| format!("invalid number for {address}: {raw_value}"))?;
                if !value.is_finite() {
                    bail!("number for {address} must be finite");
                }
                ("number", CellValue::Number(value))
            }
            "boolean" => (
                "boolean",
                CellValue::Boolean(
                    raw_value
                        .parse::<bool>()
                        .with_context(|| format!("invalid boolean for {address}: {raw_value}"))?,
                ),
            ),
            "formula" => {
                let formula = raw_value.strip_prefix('=').unwrap_or(raw_value).trim();
                if formula.is_empty() {
                    bail!("formula for {address} must not be empty");
                }
                ("formula", CellValue::Formula(formula.to_owned()))
            }
            _ => bail!(
                "unsupported spreadsheet value kind '{kind}'; expected text, number, boolean, or formula"
            ),
        };
        parsed.push(CellUpdate {
            address,
            kind,
            value,
        });
    }
    Ok(parsed)
}

fn normalize_cell_address(raw: &str) -> Result<String> {
    let address = raw.trim();
    let column_len = address.bytes().take_while(u8::is_ascii_alphabetic).count();
    if column_len == 0 || column_len == address.len() {
        bail!("invalid A1 cell address: {raw}");
    }
    let (column_text, row_text) = address.split_at(column_len);
    if column_text.len() > 3 || !row_text.bytes().all(|byte| byte.is_ascii_digit()) {
        bail!("invalid A1 cell address: {raw}");
    }
    let column = column_text.bytes().try_fold(0_u32, |value, byte| {
        value
            .checked_mul(26)?
            .checked_add(u32::from(byte.to_ascii_uppercase() - b'A' + 1))
    });
    let Some(row) = row_text.parse::<u32>().ok() else {
        bail!("cell address is outside Excel's worksheet bounds: {raw}");
    };
    if !column.is_some_and(|value| (1..=16_384).contains(&value)) || !(1..=1_048_576).contains(&row)
    {
        bail!("cell address is outside Excel's worksheet bounds: {raw}");
    }
    Ok(format!("{}{}", column_text.to_ascii_uppercase(), row))
}

fn apply_updates(sheet: &mut Worksheet, updates: &[CellUpdate]) {
    for update in updates {
        let cell = sheet.cell_mut(update.address.as_str());
        match &update.value {
            CellValue::Text(value) => cell.set_value_string(value),
            CellValue::Number(value) => cell.set_value_number(*value),
            CellValue::Boolean(value) => cell.set_value_bool(*value),
            CellValue::Formula(value) => cell.set_formula(value).set_formula_result_blank(),
        };
    }
}

fn cell_state(sheet: &Worksheet, address: &str) -> Value {
    let formula = sheet
        .cell(address)
        .map(|cell| cell.formula())
        .filter(|formula| !formula.is_empty());
    json!({
        "value": sheet.value(address),
        "formula": formula,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn reads_xlsx_with_mixed_case_worksheet_entry() -> Result<()> {
        // Exercise the indexed-name fallback in the ZIP compatibility adapter.
        let temp = tempfile::tempdir()?;
        let source = temp.path().join("source.xlsx");
        let target = temp.path().join("mixed.xlsx");
        let mut book = new_file_empty_worksheet();
        book.new_sheet("Data")
            .unwrap()
            .cell_mut("A1")
            .set_value_string("Sample");
        writer::xlsx::write(&book, &source)?;
        let mut archive = zip::ZipArchive::new(std::fs::File::open(source)?)?;
        let mut output = zip::ZipWriter::new(std::fs::File::create(&target)?);
        let mut renamed = false;
        for i in 0..archive.len() {
            let entry = archive.by_index(i)?;
            let mut name = entry.name()?.into_owned();
            if name == "xl/worksheets/sheet1.xml" {
                name.make_ascii_uppercase();
                renamed = true;
            }
            output.raw_copy_file_rename(entry, name)?;
        }
        drop(output.finish()?);
        assert!(renamed);
        assert!(read_spreadsheet(&target, 2000)?.contains("Sample"));
        Ok(())
    }

    #[test]
    fn creates_updates_and_reads_xlsx() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("budget.xlsx");
        let updates = vec![
            json!({"cell": "A1", "kind": "text", "value": "Revenue"}),
            json!({"cell": "B1", "kind": "number", "value": "1250.5"}),
            json!({"cell": "C1", "kind": "boolean", "value": "true"}),
            json!({"cell": "D1", "kind": "formula", "value": "=B1*2"}),
        ];
        update_spreadsheet(&path, "Summary", true, &updates, None).unwrap();

        let book = reader::xlsx::read(&path).unwrap();
        let sheet = book.sheet_by_name("Summary").unwrap();
        assert_eq!(sheet.value("A1"), "Revenue");
        assert_eq!(sheet.value("B1"), "1250.5");
        assert_eq!(sheet.value("C1"), "TRUE");
        assert_eq!(sheet.cell("D1").unwrap().formula(), "B1*2");

        let extracted = read_spreadsheet(&path, 2_000).unwrap();
        assert!(extracted.contains("[sheet: Summary"));
        assert!(extracted.contains("Revenue"));
    }

    #[test]
    fn verifies_typed_updates_and_uncalculated_formula_from_disk() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("expenses.xlsx");
        let updates = [
            json!({"cell":"A1","kind":"text","value":"0017"}),
            json!({"cell":"A2","kind":"text","value":"TRUE"}),
            json!({"cell":"A3","kind":"text","value":"=1+1"}),
            json!({"cell":"A4","kind":"text","value":""}),
            json!({"cell":"B2","kind":"boolean","value":"false"}),
            json!({"cell":"B3","kind":"number","value":"1.2345678901234567"}),
            json!({"cell":"B4","kind":"number","value":"0"}),
            json!({"cell":"B5","kind":"formula","value":"=SUM(B2:B4)"}),
        ];
        let result = update_spreadsheet(&path, "Expenses", true, &updates, None).unwrap();
        assert!(result.contains("verification: passed\nverified_cells: 8"));
        assert!(result.contains("B5: =SUM(B2:B4) [no cached value]"));
    }

    #[test]
    fn misplaced_formula_prevents_publication_and_preserves_original() {
        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("expenses.xlsx");
        let stage = dir.path().join("expenses.tmp");
        let mut book = new_file_empty_worksheet();
        book.new_sheet("Expenses")
            .unwrap()
            .cell_mut("A1")
            .set_value("Original");
        writer::xlsx::write(&book, &destination).unwrap();
        let original = std::fs::read(&destination).unwrap();
        let requested =
            parse_updates(&[json!({"cell":"B5","kind":"formula","value":"=SUM(B2:B4)"})]).unwrap();
        book.sheet_by_name_mut("Expenses")
            .unwrap()
            .cell_mut("B6")
            .set_formula("SUM(B2:B4)")
            .set_formula_result_blank();
        for path in [&destination, &dir.path().join("new.xlsx")] {
            writer::xlsx::write(&book, &stage).unwrap();
            let revision = ArtifactRevision::capture(path).unwrap();
            let error =
                publish_verified_spreadsheet(&stage, path, "Expenses", &requested, Some(&revision))
                    .unwrap_err()
                    .to_string();
            assert!(error.starts_with("XLSX_VERIFICATION_FAILED:"));
            assert!(error.contains("Expenses!B5"));
            assert!(error.contains("same formula found at B6"));
            assert!(!stage.exists());
        }
        assert_eq!(std::fs::read(&destination).unwrap(), original);
        assert!(!dir.path().join("new.xlsx").exists());
    }

    #[test]
    fn reads_offset_formula_with_and_without_numeric_cache() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("offset.xlsx");
        let updates = [
            json!({"cell":"B2","kind":"number","value":"1"}),
            json!({"cell":"B3","kind":"number","value":"0"}),
            json!({"cell":"B4","kind":"number","value":"-1"}),
            json!({"cell":"B5","kind":"formula","value":"=SUM(B2:B4)"}),
        ];
        update_spreadsheet(&path, "Totals", true, &updates, None).unwrap();
        let read = || read_spreadsheet(&path, 2000).unwrap();
        assert!(read().ends_with("\t1\n\t0\n\t-1\n\t=SUM(B2:B4) [no cached value]\n"));
        let mut book = reader::xlsx::read(&path).unwrap();
        book.sheet_by_name_mut("Totals")
            .unwrap()
            .cell_mut("B5")
            .set_formula_result_number(0);
        writer::xlsx::write(&book, &path).unwrap();
        assert!(read().ends_with("\t=SUM(B2:B4) [cached: 0]\n"));
        let replacement = json!({"cell": "B5", "kind": "formula", "value": "=MAX(B2:B4)"});
        update_spreadsheet(&path, "Totals", false, &[replacement], None).unwrap();
        assert!(read().ends_with("\t=MAX(B2:B4) [no cached value]\n"));
    }

    #[test]
    fn preview_is_structured_and_never_modifies_the_workbook() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("budget.xlsx");
        update_spreadsheet(
            &path,
            "Summary",
            true,
            &[
                json!({"cell": "A1", "kind": "text", "value": "Revenue"}),
                json!({"cell": "B1", "kind": "number", "value": "10"}),
            ],
            None,
        )
        .unwrap();
        let original = std::fs::read(&path).unwrap();
        let preview = preview_spreadsheet_updates(
            &path,
            "Summary",
            false,
            &[
                json!({"cell": "a1", "kind": "text", "value": "Revenue"}),
                json!({"cell": "B1", "kind": "formula", "value": "=2*10"}),
            ],
        )
        .unwrap();
        let preview: Value = serde_json::from_str(&preview).unwrap();
        assert_eq!(preview["status"], "preview");
        assert_eq!(preview["workbook_exists"], true);
        assert_eq!(preview["would_create_workbook"], false);
        assert_eq!(preview["changed_cells"], 1);
        assert_eq!(preview["unchanged_cells"], 1);
        assert_eq!(preview["updates"][0]["cell"], "A1");
        assert_eq!(preview["updates"][0]["changed"], false);
        assert_eq!(preview["updates"][1]["before"]["value"], "10");
        assert_eq!(preview["updates"][1]["after"]["formula"], "2*10");
        assert_eq!(std::fs::read(&path).unwrap(), original);
    }

    #[test]
    fn preview_detects_type_change_with_identical_display_value() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("numeric.xlsx");
        update_spreadsheet(
            &path,
            "Sheet1",
            true,
            &[json!({"cell":"A1","kind":"number","value":"17"})],
            None,
        )
        .unwrap();
        let preview = preview_spreadsheet_updates(
            &path,
            "Sheet1",
            false,
            &[json!({"cell":"A1","kind":"text","value":"17"})],
        )
        .unwrap();
        let preview: Value = serde_json::from_str(&preview).unwrap();
        assert_eq!(preview["changed_cells"], 1);
        assert_eq!(preview["updates"][0]["before"]["data_type"], "n");
        assert_eq!(preview["updates"][0]["after"]["data_type"], "s");
    }

    #[test]
    fn preview_of_new_workbook_is_virtual_and_validates_the_plan() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("planned.xlsx");
        let preview = preview_spreadsheet_updates(
            &path,
            "Forecast",
            true,
            &[json!({"cell": "XFD1048576", "kind": "boolean", "value": "true"})],
        )
        .unwrap();
        let preview: Value = serde_json::from_str(&preview).unwrap();
        assert_eq!(preview["would_create_workbook"], true);
        assert_eq!(preview["would_create_sheet"], true);
        assert_eq!(preview["updates"][0]["after"]["value"], "TRUE");
        assert!(!path.exists(), "preview must not create a workbook");

        for invalid in [
            json!({"cell": "A0", "kind": "text", "value": "x"}),
            json!({"cell": "XFE1", "kind": "text", "value": "x"}),
            json!({"cell": "A1", "kind": "number", "value": "NaN"}),
            json!({"cell": "A1", "kind": "formula", "value": "="}),
        ] {
            assert!(preview_spreadsheet_updates(&path, "Forecast", true, &[invalid]).is_err());
            assert!(!path.exists());
        }
        assert!(
            preview_spreadsheet_updates(
                &path,
                "Forecast",
                true,
                &[
                    json!({"cell": "a1", "kind": "text", "value": "first"}),
                    json!({"cell": "A1", "kind": "text", "value": "second"}),
                ],
            )
            .unwrap_err()
            .to_string()
            .contains("duplicate cell")
        );
    }
}
