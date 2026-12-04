//! Where a project keeps its files, and in which formats: the one
//! definition the writers and the validator share.

use crate::analysis::Output;
use crate::class::Kind;

use super::{DATASETS_DIR, Id, RUNS_DIR};

/// Reports every run of an analysis writes beside its outputs
/// ([`crate::output::finish`]).
pub(super) const REPORTS: &[&str] = &["job.resolved.json", "run.json"];

/// Suffix of the overviews GDAL reads beside a raster: derived, rebuilt by
/// [`crate::preview::build_overviews`], never in the inventory.
pub(super) const OVERVIEW: &str = ".ovr";

/// Extension of the files of a kind of dataset.
pub(super) fn extension(kind: Kind) -> &'static str {
    match kind {
        Kind::Raster => "tif",
        Kind::Vector => "fgb",
        Kind::Table => "csv",
        Kind::Config => "json",
    }
}

/// GDAL driver of the files of a kind of dataset; `None`: not read by GDAL.
pub(super) fn driver(kind: Kind) -> Option<&'static str> {
    match kind {
        Kind::Raster => Some("GTiff"),
        Kind::Vector => Some("FlatGeobuf"),
        Kind::Table => Some("CSV"),
        Kind::Config => None,
    }
}

/// File of imported dataset `id`.
pub(super) fn dataset_file(id: Id, kind: Kind) -> String {
    format!("{DATASETS_DIR}/{id}.{}", extension(kind))
}

/// Output directory of run `id`.
pub(super) fn run_dir(id: Id) -> String {
    format!("{RUNS_DIR}/{id}")
}

/// File `name` of run `id`.
pub(super) fn run_file(id: Id, name: &str) -> String {
    format!("{RUNS_DIR}/{id}/{name}")
}

/// Files a run of an analysis of outputs `outputs` keeps itself rather
/// than as datasets: its outputs of no class, then its reports.
pub(super) fn run_own_files(outputs: &[Output]) -> impl Iterator<Item = &'static str> + '_ {
    outputs
        .iter()
        .filter(|o| o.class.is_none())
        .map(|o| o.file)
        .chain(REPORTS.iter().copied())
}

/// Whether GDAL reads the file `path` (relative to the project): a
/// dataset of a kind it reads, not a report.
pub(super) fn read_by_gdal(path: &str) -> bool {
    [Kind::Raster, Kind::Vector, Kind::Table]
        .into_iter()
        .any(|kind| path.ends_with(&format!(".{}", extension(kind))))
}

/// Whether `path` (relative to the project) can hold overviews: a raster.
pub(super) fn has_overviews(path: &str) -> bool {
    path.ends_with(&format!(".{}", extension(Kind::Raster)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_follow_the_layout() {
        assert_eq!(dataset_file(3, Kind::Vector), "datasets/3.fgb");
        assert_eq!(run_dir(7), "runs/7");
        assert_eq!(run_file(7, "run.json"), "runs/7/run.json");
        assert!(has_overviews("runs/7/travel_time_seconds.tif"));
        assert!(!has_overviews("datasets/3.fgb"));
    }
}
