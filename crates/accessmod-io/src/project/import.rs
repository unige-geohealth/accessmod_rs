//! Importing files into a project.
//!
//! - Rasters must lie on the project lattice, in its CRS (no resampling or
//!   reprojection here). They are copied on the whole project grid, with
//!   their cell type and NoData value, as tiled GeoTIFF; cells they do not
//!   cover are NoData. Overviews and statistics follow
//!   ([`crate::preview`]). A floating-point raster of an integer class
//!   (land cover, as inAccessMod writes it) is written as Int32 when every
//!   value is whole, and refused otherwise.
//! - Vector layers are copied to FlatGeobuf in the project CRS with every
//!   attribute; their geometries must suit the class (points for
//!   facilities, polygons for zones, …).
//! - Tables are CSV files with a header, copied as they are, or a sheet of
//!   an XLSX workbook (the first unless one is named), written as CSV.

use std::path::{Path, PathBuf};

use gdal::raster::{GdalDataType, GdalType};
use gdal::vector::{Geometry, LayerAccess, OGRwkbGeometryType};

use super::{DatasetRecord, Origin, Project, Summary, TableSummary, VectorSummary};
use crate::analysis::Cancelled;
use crate::class::{DataClass, Kind};
use crate::error::{Error, Result};
use crate::grid::GridSpec;
use crate::output::{CsvWriter, FLOAT_NODATA, GeoTiff, csv_field};
use crate::preview::{self, Resampling};
use crate::raster::{AlignedBand, for_each_chunk, open_aligned_raster, open_class_raster};
use crate::resources::ExecutionSettings;
use crate::vector::{FeatureWriter, PointMove, VectorLayer, relocate_points};

/// Options of an import.
#[derive(Debug, Clone, Default)]
pub struct ImportOptions {
    /// Layer of a vector dataset, or sheet of a workbook; the first when
    /// `None`.
    pub layer: Option<String>,
}

impl Project {
    /// Import `source` as a dataset of `class` tagged `tags`.
    pub fn import(
        &self,
        source: &Path,
        class: DataClass,
        tags: &[String],
        options: &ImportOptions,
        settings: &ExecutionSettings,
        cancelled: Cancelled<'_>,
    ) -> Result<DatasetRecord> {
        if class == DataClass::Dem {
            return Err(Error::invalid(
                "a project has one DEM, given when the project is created",
            ));
        }
        if !class.importable() {
            return Err(Error::invalid(format!(
                "{} datasets ({}) are written by analyses, not imported",
                class.label(),
                class.code()
            )));
        }
        let origin = source.display().to_string();
        self.import_any(
            source, &origin, class, tags, options, None, settings, cancelled,
        )
    }

    /// A dataset of an AccessMod 5 data archive ([`crate::am5`]): any class
    /// but the DEM, outputs included; `origin` names the file in the archive.
    /// AccessMod 5 travel times are minutes: they are written in seconds.
    pub(crate) fn import_am5(
        &self,
        source: &Path,
        origin: &str,
        class: DataClass,
        tags: &[String],
        settings: &ExecutionSettings,
        cancelled: Cancelled<'_>,
    ) -> Result<DatasetRecord> {
        let scale =
            matches!(class, DataClass::TravelTime | DataClass::TravelTimeImported).then_some(60.0);
        self.import_any(
            source,
            origin,
            class,
            tags,
            &ImportOptions::default(),
            scale,
            settings,
            cancelled,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn import_any(
        &self,
        source: &Path,
        origin: &str,
        class: DataClass,
        tags: &[String],
        options: &ImportOptions,
        scale: Option<f64>,
        settings: &ExecutionSettings,
        cancelled: Cancelled<'_>,
    ) -> Result<DatasetRecord> {
        let grid = self.grid()?;
        let converted = match (class.kind(), scale) {
            (Kind::Raster, None) if integer_class(class) => float_band(source),
            _ => None,
        };
        self.import_with(
            source,
            origin,
            converted,
            class,
            tags,
            options,
            |target| match class.kind() {
                Kind::Raster => match scale {
                    Some(factor) => {
                        copy_scaled(source, target, &grid, class, factor, settings, cancelled)
                    }
                    None => copy_raster(source, target, &grid, class, settings, cancelled),
                },
                Kind::Vector => copy_vector(
                    source,
                    target,
                    &grid,
                    class,
                    options.layer.as_deref(),
                    cancelled,
                ),
                Kind::Table => copy_table(source, target, options.layer.as_deref(), cancelled),
                Kind::Config => Err(config_is_a_job()),
            },
            cancelled,
        )
    }

    /// A new facilities dataset (`tags`): facilities dataset `id` with the
    /// facilities of `moves` placed anew (Toolbox › Interactive map). The
    /// source stays as it is: runs that read it replay unchanged.
    pub fn relocate(
        &self,
        id: super::Id,
        moves: &[PointMove],
        tags: &[String],
        settings: &ExecutionSettings,
        cancelled: Cancelled<'_>,
    ) -> Result<DatasetRecord> {
        let record = self.dataset(id)?;
        if record.class != DataClass::Facility {
            return Err(Error::invalid(format!(
                "dataset {id} is not a facilities dataset"
            )));
        }
        if moves.is_empty() {
            return Err(Error::invalid("no facility was moved"));
        }
        let source = self.resolve(Path::new(&record.file))?;
        self.import_with(
            &source,
            &source.display().to_string(),
            None,
            DataClass::Facility,
            tags,
            &ImportOptions::default(),
            |target| {
                relocate_points(&source, target, moves)?;
                summarise(target, DataClass::Facility, settings, cancelled)
            },
            cancelled,
        )
    }

    /// Import the DEM that defines the grid (project creation).
    pub(super) fn import_dem(
        &self,
        source: &Path,
        settings: &ExecutionSettings,
        cancelled: Cancelled<'_>,
    ) -> Result<DatasetRecord> {
        let (_, grid) = GridSpec::open_dem(source)?;
        self.import_with(
            source,
            &source.display().to_string(),
            None,
            DataClass::Dem,
            &["dem".to_owned()],
            &ImportOptions::default(),
            |target| copy_raster(source, target, &grid, DataClass::Dem, settings, cancelled),
            cancelled,
        )
    }

    /// Reserve a row, write the file with `write`, complete the row; on
    /// failure nothing is left.
    #[allow(clippy::too_many_arguments)]
    fn import_with(
        &self,
        source: &Path,
        origin: &str,
        converted_from: Option<String>,
        class: DataClass,
        tags: &[String],
        options: &ImportOptions,
        write: impl FnOnce(&Path) -> Result<Summary>,
        cancelled: Cancelled<'_>,
    ) -> Result<DatasetRecord> {
        if !source.exists() {
            return Err(Error::invalid(format!(
                "{} does not exist",
                source.display()
            )));
        }
        let _hold = self.activity()?;
        let origin = Origin::Import {
            source: origin.to_owned(),
            layer: options.layer.clone(),
            converted_from,
        };
        let (id, file) = self.reserve(class, tags, &origin)?;
        let result = self
            .resolve(Path::new(&file))
            .and_then(|target| write(&target))
            .and_then(|summary| self.complete(id, &file, &summary, cancelled));
        if result.is_err() {
            self.abandon(id, &file);
        }
        result
    }
}

/// Summary of a file already written.
pub(super) fn summarise(
    path: &Path,
    class: DataClass,
    settings: &ExecutionSettings,
    cancelled: Cancelled<'_>,
) -> Result<Summary> {
    match class.kind() {
        Kind::Raster => preview::build(path, resampling(class), settings.threads, cancelled)
            .map(Summary::Raster),
        Kind::Vector => vector_summary(path).map(Summary::Vector),
        Kind::Table => table_summary(path).map(Summary::Table),
        Kind::Config => Err(config_is_a_job()),
    }
}

fn config_is_a_job() -> Error {
    Error::invalid("analysis parameters are saved jobs of the project, not datasets")
}

/// Overview resampling of a raster class.
pub fn resampling(class: DataClass) -> Resampling {
    match class {
        DataClass::LandCover
        | DataClass::LandCoverMerged
        | DataClass::CostAllocation
        | DataClass::Exclusion => Resampling::Nearest,
        _ => Resampling::Average,
    }
}

/// Classes stored as integer classes.
fn integer_class(class: DataClass) -> bool {
    matches!(
        class,
        DataClass::LandCover | DataClass::LandCoverMerged | DataClass::CostAllocation
    )
}

// ---- rasters --------------------------------------------------------------

/// A raster cell type that can be copied.
trait Cell: GdalType + Copy {
    fn from_f64(value: f64) -> Self;
    fn to_f64(self) -> f64;
    /// Candidate NoData values for cells the source does not cover, when it
    /// has none, in order of preference.
    fn fills() -> &'static [f64];
    /// TIFF predictor: 2 for integers, 3 for floats.
    const PREDICTOR: u8;
}

macro_rules! integer_cell {
    ($($t:ty),+) => {$(
        impl Cell for $t {
            fn from_f64(value: f64) -> Self {
                value as $t
            }
            fn to_f64(self) -> f64 {
                self as f64
            }
            fn fills() -> &'static [f64] {
                &[<$t>::MAX as f64, <$t>::MIN as f64, (<$t>::MAX - 1) as f64]
            }
            const PREDICTOR: u8 = 2;
        }
    )+};
}

integer_cell!(u8, i8, u16, i16, u32, i32, u64, i64);

impl Cell for f32 {
    fn from_f64(value: f64) -> Self {
        value as f32
    }
    fn to_f64(self) -> f64 {
        f64::from(self)
    }
    fn fills() -> &'static [f64] {
        &[f64::NAN]
    }
    const PREDICTOR: u8 = 3;
}

impl Cell for f64 {
    fn from_f64(value: f64) -> Self {
        value
    }
    fn to_f64(self) -> f64 {
        self
    }
    fn fills() -> &'static [f64] {
        &[f64::NAN]
    }
    const PREDICTOR: u8 = 3;
}

fn copy_raster(
    source: &Path,
    target: &Path,
    grid: &GridSpec,
    class: DataClass,
    settings: &ExecutionSettings,
    cancelled: Cancelled<'_>,
) -> Result<Summary> {
    let role = class.label();
    let (dataset, alignment) = if integer_class(class) && float_band(source).is_none() {
        open_class_raster(source, grid, role)?
    } else {
        open_aligned_raster(source, grid, role)?
    };
    let band = AlignedBand::new(&dataset, source, alignment, grid)?;
    let band_type = dataset
        .rasterband(1)
        .map_err(Error::gdal(source))?
        .band_type();
    let threads = settings.threads;
    if integer_class(class) && !band_type.is_integer() {
        copy_whole(
            &band, source, target, grid, role, band_type, threads, cancelled,
        )?;
        return preview::build(target, resampling(class), threads, cancelled).map(Summary::Raster);
    }
    match band_type {
        GdalDataType::UInt8 => copy_typed::<u8>(&band, target, grid, threads, cancelled),
        GdalDataType::Int8 => copy_typed::<i8>(&band, target, grid, threads, cancelled),
        GdalDataType::UInt16 => copy_typed::<u16>(&band, target, grid, threads, cancelled),
        GdalDataType::Int16 => copy_typed::<i16>(&band, target, grid, threads, cancelled),
        GdalDataType::UInt32 => copy_typed::<u32>(&band, target, grid, threads, cancelled),
        GdalDataType::Int32 => copy_typed::<i32>(&band, target, grid, threads, cancelled),
        GdalDataType::UInt64 => copy_typed::<u64>(&band, target, grid, threads, cancelled),
        GdalDataType::Int64 => copy_typed::<i64>(&band, target, grid, threads, cancelled),
        GdalDataType::Float32 => copy_typed::<f32>(&band, target, grid, threads, cancelled),
        GdalDataType::Float64 => copy_typed::<f64>(&band, target, grid, threads, cancelled),
        other => Err(Error::invalid(format!(
            "{role} {}: unsupported band type {}",
            source.display(),
            other.name()
        ))),
    }?;
    preview::build(target, resampling(class), threads, cancelled).map(Summary::Raster)
}

/// A raster written in 64-bit floats, every value times `factor` (e.g.
/// minutes to seconds); NoData and uncovered cells are [`FLOAT_NODATA`].
fn copy_scaled(
    source: &Path,
    target: &Path,
    grid: &GridSpec,
    class: DataClass,
    factor: f64,
    settings: &ExecutionSettings,
    cancelled: Cancelled<'_>,
) -> Result<Summary> {
    let (dataset, alignment) = open_aligned_raster(source, grid, class.label())?;
    let band = AlignedBand::new(&dataset, source, alignment, grid)?;
    let nodata = band.nodata();
    let threads = settings.threads;
    let out = GeoTiff::create::<f64>(target, grid, 3, threads, FLOAT_NODATA)?;
    let mut buffer: Vec<f64> = Vec::new();
    for_each_chunk(0..grid.rows, 0..grid.cols, cancelled, |rows, cols| {
        let window = band.read::<f64>(rows.clone(), cols.clone())?;
        buffer.clear();
        for row in rows.clone() {
            for col in cols.clone() {
                let value = window
                    .as_ref()
                    .and_then(|w| w.get(row, col))
                    .filter(|v| v.is_finite() && Some(*v) != nodata);
                buffer.push(value.map_or(FLOAT_NODATA, |v| v * factor));
            }
        }
        out.write(rows, cols, &mut buffer)
    })?;
    out.close()?;
    preview::build(target, resampling(class), threads, cancelled).map(Summary::Raster)
}

/// A NoData value for cells the source does not cover, when it has none:
/// one the source never holds, so no value turns into NoData.
fn free_fill<T: Cell>(band: &AlignedBand<'_>, cancelled: Cancelled<'_>) -> Result<f64> {
    let candidates = T::fills();
    let mut present = vec![false; candidates.len()];
    band.for_each_covered_row::<T>(cancelled, |_, _, values| {
        for value in values {
            let value = value.to_f64();
            for (seen, candidate) in present.iter_mut().zip(candidates) {
                // NaN equals nothing: it is always free.
                *seen |= value == *candidate;
            }
        }
        Ok(())
    })?;
    candidates
        .iter()
        .zip(&present)
        .find(|(_, seen)| !**seen)
        .map(|(value, _)| *value)
        .ok_or_else(|| {
            Error::invalid(
                "the raster covers part of the project grid, has no NoData value, and holds \
                 every candidate NoData value of its type: set a NoData value before importing",
            )
        })
}

/// The floating-point type of band 1 of `source` (`Float32`, `Float64`),
/// or `None` when it is an integer type or cannot be read (the copy then
/// reports why).
fn float_band(source: &Path) -> Option<String> {
    let dataset = gdal::Dataset::open(source).ok()?;
    let band_type = dataset.rasterband(1).ok()?.band_type();
    (!band_type.is_integer()).then(|| band_type.name())
}

/// What a scan of a floating-point class raster found.
#[derive(Debug, Default)]
struct WholeScan {
    /// First value that is not a whole number within Int32, with its cell.
    offending: Option<(f64, usize, usize)>,
    /// Which [`i32`] fill candidates the values hold.
    present: [bool; 3],
}

/// A floating-point raster of an integer class written as Int32: every value
/// that is not NoData (the source's, NaN or infinite) must be a whole number
/// within Int32, or nothing is written.
#[allow(clippy::too_many_arguments)]
fn copy_whole(
    band: &AlignedBand<'_>,
    source: &Path,
    target: &Path,
    grid: &GridSpec,
    role: &str,
    band_type: GdalDataType,
    threads: usize,
    cancelled: Cancelled<'_>,
) -> Result<()> {
    let source_nodata = band.nodata();
    let is_nodata = |v: f64| !v.is_finite() || Some(v) == source_nodata;
    let fits = |v: f64| v.fract() == 0.0 && v >= f64::from(i32::MIN) && v <= f64::from(i32::MAX);
    let candidates = <i32 as Cell>::fills();
    let mut scan = WholeScan::default();
    band.for_each_covered_row::<f64>(cancelled, |row, first_col, values| {
        for (i, &value) in values.iter().enumerate() {
            if is_nodata(value) {
                continue;
            }
            if !fits(value) {
                scan.offending.get_or_insert((value, row, first_col + i));
                continue;
            }
            for (seen, candidate) in scan.present.iter_mut().zip(candidates) {
                *seen |= value == *candidate;
            }
        }
        Ok(())
    })?;
    if let Some((value, row, col)) = scan.offending {
        return Err(Error::Validation {
            issues: vec![format!(
                "{role} {}: classes must be integers, {} holds {value} (row {row}, column {col})",
                source.display(),
                band_type.name()
            )],
        });
    }
    let nodata = match source_nodata.filter(|v| v.is_finite() && fits(*v)) {
        Some(value) => value,
        None => candidates
            .iter()
            .zip(&scan.present)
            .find(|(_, seen)| !**seen)
            .map(|(value, _)| *value)
            .ok_or_else(|| {
                Error::invalid(format!(
                    "{role} {}: no Int32 NoData value is free (the raster holds every candidate)",
                    source.display()
                ))
            })?,
    };
    let fill = nodata as i32;
    let out = GeoTiff::create_with::<i32>(
        target,
        grid,
        <i32 as Cell>::PREDICTOR,
        threads,
        Some(nodata),
    )?;
    let mut buffer: Vec<i32> = Vec::new();
    for_each_chunk(0..grid.rows, 0..grid.cols, cancelled, |rows, cols| {
        let window = band.read::<f64>(rows.clone(), cols.clone())?;
        buffer.clear();
        for row in rows.clone() {
            for col in cols.clone() {
                let value = window.as_ref().and_then(|w| w.get(row, col));
                // Exact: the scan checked every value.
                buffer.push(value.filter(|v| !is_nodata(*v)).map_or(fill, |v| v as i32));
            }
        }
        out.write(rows, cols, &mut buffer)
    })?;
    out.close()
}

fn copy_typed<T: Cell>(
    band: &AlignedBand<'_>,
    target: &Path,
    grid: &GridSpec,
    threads: usize,
    cancelled: Cancelled<'_>,
) -> Result<()> {
    let (covered_rows, covered_cols) = band.coverage();
    let whole = covered_rows == (0..grid.rows) && covered_cols == (0..grid.cols);
    let nodata = match band.nodata() {
        Some(value) => Some(value),
        None if whole => None,
        None => Some(free_fill::<T>(band, cancelled)?),
    };
    let out = GeoTiff::create_with::<T>(target, grid, T::PREDICTOR, threads, nodata)?;
    let fill = T::from_f64(nodata.unwrap_or(0.0));
    let mut buffer: Vec<T> = Vec::new();
    for_each_chunk(0..grid.rows, 0..grid.cols, cancelled, |rows, cols| {
        let window = band.read::<T>(rows.clone(), cols.clone())?;
        buffer.clear();
        for row in rows.clone() {
            for col in cols.clone() {
                let value = window.as_ref().and_then(|w| w.get(row, col));
                buffer.push(value.unwrap_or(fill));
            }
        }
        out.write(rows, cols, &mut buffer)
    })?;
    out.close()
}

// ---- vectors --------------------------------------------------------------

/// Geometry families a vector class accepts.
fn accepts(class: DataClass, family: Family) -> bool {
    use Family::*;
    match class {
        DataClass::Facility | DataClass::FacilityNew => family == Point,
        DataClass::Road => family == Line,
        DataClass::Barrier => matches!(family, Line | Polygon),
        DataClass::Zone | DataClass::Catchment | DataClass::CatchmentNew => family == Polygon,
        _ => true,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Family {
    Point,
    Line,
    Polygon,
    Other,
}

fn family(kind: OGRwkbGeometryType::Type) -> Family {
    // SAFETY: a pure function of its argument.
    let flat = unsafe { gdal_sys::OGR_GT_Flatten(kind) };
    match flat {
        OGRwkbGeometryType::wkbPoint | OGRwkbGeometryType::wkbMultiPoint => Family::Point,
        OGRwkbGeometryType::wkbLineString | OGRwkbGeometryType::wkbMultiLineString => Family::Line,
        OGRwkbGeometryType::wkbPolygon | OGRwkbGeometryType::wkbMultiPolygon => Family::Polygon,
        _ => Family::Other,
    }
}

fn copy_vector(
    source: &Path,
    target: &Path,
    grid: &GridSpec,
    class: DataClass,
    layer: Option<&str>,
    cancelled: Cancelled<'_>,
) -> Result<Summary> {
    let role = class.label();
    let input = VectorLayer::open(source, layer, None, grid, role)?;
    let dataset = input.dataset()?;
    let mut layer = input.layer(&dataset)?;
    let fields: Vec<(String, gdal::vector::OGRFieldType::Type)> = layer
        .defn()
        .fields()
        .map(|f| (f.name(), f.field_type()))
        .collect();
    if let Some((name, _)) = fields.iter().find(|(_, t)| is_list(*t)) {
        return Err(input.invalid(format!(
            "field {name:?} holds a list, which a project layer (FlatGeobuf) cannot store"
        )));
    }
    let kind = layer
        .defn()
        .geom_fields()
        .next()
        .map_or(OGRwkbGeometryType::wkbUnknown, |g| g.field_type());
    // A shapefile declares polygons or lines whatever it holds: when some
    // features are multi-part, the layer is written multi-part and every
    // single-part feature is wrapped (FlatGeobuf refuses mixed types).
    // SAFETY: pure functions on geometry type codes.
    let flat = |t| unsafe { gdal_sys::OGR_GT_Flatten(t) };
    let collection = unsafe { gdal_sys::OGR_GT_GetCollection(kind) };
    let mut promote = false;
    if dataset.driver().short_name() == "ESRI Shapefile"
        && collection != OGRwkbGeometryType::wkbUnknown
        && flat(collection) != flat(kind)
    {
        for (index, feature) in layer.features().enumerate() {
            if index % 1024 == 0 && cancelled() {
                return Err(Error::Cancelled);
            }
            if feature
                .geometry()
                .is_some_and(|g| flat(g.geometry_type()) == flat(collection))
            {
                promote = true;
                break;
            }
        }
    }
    let kind = if promote { collection } else { kind };
    let field_refs: Vec<(&str, gdal::vector::OGRFieldType::Type)> =
        fields.iter().map(|(n, t)| (n.as_str(), *t)).collect();
    let mut out = FeatureWriter::create(target, &input.name, &grid.srs, kind, &field_refs)?;
    let mut count = 0u64;
    for (index, feature) in layer.features().enumerate() {
        if index % 1024 == 0 && cancelled() {
            return Err(Error::Cancelled);
        }
        let problem = |issue: &str| {
            input.invalid(format!(
                "feature {} {issue}",
                feature.fid().map_or(index as u64, |f| f)
            ))
        };
        let Some(geometry) = feature.geometry() else {
            return Err(problem("has no geometry"));
        };
        let geometry_family = family(geometry.geometry_type());
        if !accepts(class, geometry_family) {
            return Err(problem(&format!(
                "is a {}, which a {role} layer cannot hold",
                geometry.geometry_name().to_lowercase()
            )));
        }
        let mut geometry: Geometry = input.to_grid_geometry(geometry).map_err(problem)?;
        if promote && flat(geometry.geometry_type()) != flat(kind) {
            let mut multi = Geometry::empty(kind).map_err(Error::gdal(source))?;
            multi.add_geometry(geometry).map_err(Error::gdal(source))?;
            geometry = multi;
        }
        let values = fields
            .iter()
            .enumerate()
            .map(|(i, (name, _))| {
                feature
                    .field(i)
                    .map_err(|e| problem(&format!("field {name:?} cannot be read ({e})")))
            })
            .collect::<Result<Vec<_>>>()?;
        out.write(geometry, &values)?;
        count += 1;
    }
    out.close()?;
    Ok(Summary::Vector(VectorSummary {
        features: count,
        geometry: geometry_name(kind),
        fields: fields.into_iter().map(|(n, _)| n).collect(),
    }))
}

/// Whether an OGR field type is a list.
fn is_list(kind: gdal::vector::OGRFieldType::Type) -> bool {
    use gdal::vector::OGRFieldType as T;
    [
        T::OFTIntegerList,
        T::OFTInteger64List,
        T::OFTRealList,
        T::OFTStringList,
    ]
    .contains(&kind)
}

fn geometry_name(kind: OGRwkbGeometryType::Type) -> String {
    // SAFETY: OGRGeometryTypeToName returns a static string for any type.
    unsafe {
        std::ffi::CStr::from_ptr(gdal_sys::OGRGeometryTypeToName(kind))
            .to_string_lossy()
            .into_owned()
    }
}

/// Summary of a vector file already written (run outputs).
fn vector_summary(path: &Path) -> Result<VectorSummary> {
    let dataset = gdal::Dataset::open(path).map_err(Error::gdal(path))?;
    let layer = dataset.layer(0).map_err(Error::gdal(path))?;
    let kind = layer
        .defn()
        .geom_fields()
        .next()
        .map_or(OGRwkbGeometryType::wkbUnknown, |g| g.field_type());
    Ok(VectorSummary {
        features: layer.feature_count(),
        geometry: geometry_name(kind),
        fields: layer.defn().fields().map(|f| f.name()).collect(),
    })
}

// ---- tables ---------------------------------------------------------------

fn copy_table(
    source: &Path,
    target: &Path,
    sheet: Option<&str>,
    cancelled: Cancelled<'_>,
) -> Result<Summary> {
    if is_xlsx(source) {
        xlsx_to_csv(source, target, sheet, cancelled)?;
        return Ok(Summary::Table(table_summary(target)?));
    }
    let summary = table_summary(source)?;
    std::fs::copy(source, target).map_err(Error::file(target))?;
    Ok(Summary::Table(summary))
}

/// A workbook by its name; read by calamine, never by GDAL.
fn is_xlsx(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("xlsx"))
}

/// Write `sheet` (the first when `None`) of workbook `source` as CSV: its
/// first row is the header, every cell is written as text. Read in Rust
/// (calamine), not by GDAL: bundled GDAL builds have no XLSX driver.
fn xlsx_to_csv(
    source: &Path,
    target: &Path,
    sheet: Option<&str>,
    cancelled: Cancelled<'_>,
) -> Result<()> {
    use calamine::{Reader, Xlsx, open_workbook};
    let invalid = |why: String| Error::invalid(format!("{}: {why}", source.display()));
    let mut workbook: Xlsx<_> = open_workbook(source)
        .map_err(|e| invalid(format!("not a readable XLSX workbook ({e})")))?;
    let name = match sheet {
        Some(name) => name.to_owned(),
        None => workbook
            .sheet_names()
            .first()
            .cloned()
            .ok_or_else(|| invalid("no sheet".into()))?,
    };
    let range = workbook
        .worksheet_range(&name)
        .map_err(|_| invalid(format!("no sheet {name:?}")))?;
    let mut rows = range.rows();
    let header: Vec<String> = rows
        .next()
        .map(|r| r.iter().map(cell_text).collect())
        .unwrap_or_default();
    if header.iter().all(String::is_empty) {
        return Err(invalid("empty sheet".into()));
    }
    let text = |s: String| csv_field(&serde_json::Value::String(s));
    let mut out = CsvWriter::create(
        target,
        &header.into_iter().map(text).collect::<Vec<_>>().join(","),
    )?;
    for row in rows {
        if cancelled() {
            return Err(Error::Cancelled);
        }
        // Rows without any value (formatting only) are not records.
        if row.iter().all(|c| matches!(c, calamine::Data::Empty)) {
            continue;
        }
        out.record(&row.iter().map(|c| text(cell_text(c))).collect::<Vec<_>>())?;
    }
    out.finish()
}

/// A cell as text: whole numbers without a decimal part (`5`, not `5.0`),
/// other numbers in their shortest form, dates in ISO 8601.
fn cell_text(cell: &calamine::Data) -> String {
    use calamine::Data;
    match cell {
        Data::Empty => String::new(),
        Data::String(s) | Data::DateTimeIso(s) | Data::DurationIso(s) => s.clone(),
        Data::Int(i) => i.to_string(),
        Data::Float(f) if f.fract() == 0.0 && f.abs() < 1e15 => format!("{f:.0}"),
        Data::Float(f) => f.to_string(),
        Data::Bool(b) => b.to_string(),
        Data::DateTime(d) => d
            .as_datetime()
            .map_or_else(|| d.as_f64().to_string(), |t| format!("{t:?}")),
        Data::Error(e) => format!("#{e:?}"),
    }
}

/// Header and record count of a CSV file (RFC 4180).
fn table_summary(path: &Path) -> Result<TableSummary> {
    let page = crate::rows::table_rows(path, 0, 0)?;
    Ok(TableSummary {
        rows: page.total,
        columns: page.columns,
    })
}

/// GDAL drivers a file sent by a user may be read with: formats that never
/// read other files they name. A VRT, for one, would open any file of the
/// server; GDAL identifies formats by content, so the extension is no guard.
/// ERDAS Imagine (HFA) may name a spill file (`.ige`) or a dependent file
/// (`.rrd`): [`check_self_contained`] also confines every file GDAL reads.
/// XYZ is how a raster read may see a CSV of numbers.
const SELF_CONTAINED: &[&str] = &[
    "GTiff",
    "HFA",
    "XYZ",
    "ESRI Shapefile",
    "GPKG",
    "FlatGeobuf",
    "GeoJSON",
    "CSV",
    "XLSX",
];

/// Check that `path`, a file sent by a user (an upload), reads nothing but
/// itself and its companion files in its own directory: a GeoTIFF, ERDAS
/// Imagine, shapefile, GeoPackage, FlatGeobuf or GeoJSON layer, or a CSV or
/// XLSX table. Imports open files with any driver, so the driver a raster
/// or a vector read would pick must be one of [`SELF_CONTAINED`], whatever
/// the file is named.
pub fn check_self_contained(path: &Path) -> Result<()> {
    let name = path
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let unsupported = || {
        Error::invalid(format!(
            "{name}: not a supported file (GeoTIFF, ERDAS Imagine, shapefile, GeoPackage, \
             FlatGeobuf, GeoJSON, CSV or XLSX)"
        ))
    };
    for flags in [
        gdal::GdalOpenFlags::GDAL_OF_RASTER,
        gdal::GdalOpenFlags::GDAL_OF_VECTOR,
    ] {
        if identify(path, flags)?.is_some_and(|d| !SELF_CONTAINED.contains(&d.as_str())) {
            return Err(unsupported());
        }
    }
    // A workbook is one zip file, read by calamine only (bundled GDAL has no
    // XLSX driver): no other GDAL driver claims it, and it must open.
    if is_xlsx(path) {
        use calamine::Reader;
        let workbook: calamine::Xlsx<_> =
            calamine::open_workbook(path).map_err(|_| unsupported())?;
        return if workbook.sheet_names().is_empty() {
            Err(unsupported())
        } else {
            Ok(())
        };
    }
    let options = gdal::DatasetOptions {
        open_flags: gdal::GdalOpenFlags::GDAL_OF_RASTER
            | gdal::GdalOpenFlags::GDAL_OF_VECTOR
            | gdal::GdalOpenFlags::GDAL_OF_READONLY,
        allowed_drivers: Some(SELF_CONTAINED),
        ..gdal::DatasetOptions::default()
    };
    let dataset = gdal::Dataset::open_ex(path, options).map_err(|_| unsupported())?;
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    if !confined(&file_list(&dataset), dir) {
        return Err(Error::invalid(format!(
            "{name}: the file names other files outside its upload"
        )));
    }
    Ok(())
}

/// The GDAL driver that reads `path` as data of `kind` (raster drivers for
/// rasters, vector drivers otherwise), e.g. `GTiff`; `None` when none does.
pub(super) fn driver_of(path: &Path, kind: crate::class::Kind) -> Result<Option<String>> {
    let flags = match kind {
        crate::class::Kind::Raster => gdal::GdalOpenFlags::GDAL_OF_RASTER,
        _ => gdal::GdalOpenFlags::GDAL_OF_VECTOR,
    };
    identify(path, flags)
}

/// Short name of the driver GDAL would open `path` with for `flags`
/// (raster or vector), without opening it; `None` when no driver would.
fn identify(path: &Path, flags: gdal::GdalOpenFlags) -> Result<Option<String>> {
    let c_path = path
        .to_str()
        .and_then(|p| std::ffi::CString::new(p).ok())
        .ok_or_else(|| Error::invalid(format!("{}: unsupported file name", path.display())))?;
    // SAFETY: `c_path` outlives the call; no allowed-driver or file lists.
    // A driver handle is owned by GDAL's driver manager and never freed; its
    // short name is a C string GDAL keeps, copied before returning.
    unsafe {
        let driver = gdal_sys::GDALIdentifyDriverEx(
            c_path.as_ptr(),
            flags.bits(),
            std::ptr::null(),
            std::ptr::null(),
        );
        if driver.is_null() {
            return Ok(None);
        }
        let name = gdal_sys::GDALGetDriverShortName(driver);
        Ok((!name.is_null()).then(|| {
            std::ffi::CStr::from_ptr(name)
                .to_string_lossy()
                .into_owned()
        }))
    }
}

/// Whether every file of `files` lies in `dir` (symbolic links resolved);
/// a file that does not exist is outside.
fn confined(files: &[PathBuf], dir: &Path) -> bool {
    let Ok(dir) = dir.canonicalize() else {
        return false;
    };
    files.iter().all(|f| {
        f.canonicalize()
            .is_ok_and(|f| f.parent().is_some_and(|p| p == dir))
    })
}

/// Files GDAL reads for `dataset` (`GDALGetFileList`): the main file and its
/// companions, spill and dependent files included.
fn file_list(dataset: &gdal::Dataset) -> Vec<PathBuf> {
    // SAFETY: the dataset handle is valid while `dataset` lives; the list is
    // a NULL-terminated array of C strings owned by the caller, read before
    // it is freed with `CSLDestroy` (which accepts NULL).
    unsafe {
        let list = gdal_sys::GDALGetFileList(dataset.c_dataset());
        let mut files = Vec::new();
        if !list.is_null() {
            let mut i = 0;
            while !(*list.add(i)).is_null() {
                let name = std::ffi::CStr::from_ptr(*list.add(i));
                files.push(PathBuf::from(name.to_string_lossy().into_owned()));
                i += 1;
            }
        }
        gdal_sys::CSLDestroy(list);
        files
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes_accept_their_geometries() {
        assert!(accepts(DataClass::Facility, Family::Point));
        assert!(!accepts(DataClass::Facility, Family::Polygon));
        assert!(accepts(DataClass::Barrier, Family::Line));
        assert!(accepts(DataClass::Barrier, Family::Polygon));
        assert!(!accepts(DataClass::Zone, Family::Line));
        assert!(accepts(DataClass::ExclusionVector, Family::Point));
    }

    #[test]
    fn files_must_lie_in_their_directory() {
        let root = std::env::temp_dir().join(format!("am-confined-{}", std::process::id()));
        let (inside, outside) = (root.join("upload"), root.join("other"));
        std::fs::create_dir_all(&inside).expect("dir");
        std::fs::create_dir_all(&outside).expect("dir");
        std::fs::write(inside.join("a.img"), b"").expect("file");
        std::fs::write(outside.join("a.ige"), b"").expect("file");
        assert!(confined(&[inside.join("a.img")], &inside));
        assert!(!confined(&[inside.join("../other/a.ige")], &inside));
        assert!(!confined(&[inside.join("missing.ige")], &inside));
        assert!(!confined(&[inside.join("a.img")], &root.join("none")));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn multi_geometries_share_their_family() {
        assert_eq!(family(OGRwkbGeometryType::wkbMultiPolygon), Family::Polygon);
        assert_eq!(family(OGRwkbGeometryType::wkbPoint25D), Family::Point);
        assert_eq!(family(OGRwkbGeometryType::wkbLineStringZM), Family::Line);
    }
}
