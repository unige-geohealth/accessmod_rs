#!/bin/sh
# Data of the map of the home page: Belize, travel time from its health
# facilities (anisotropic, walking off the roads, motorized on them), and the
# elevation around it, on one UTM 16N grid of 500 m.
#
#   sh site/scripts/belize.sh <travel_time_seconds.tif> <dem.tif> <facilities> <country> <ferries>
#
# The travel time is the output of a travel-time run on a project made with
# Project › New from a region (Belize, default walking and motorized
# scenario); the DEM is Copernicus GLO-90 over the same region, the
# facilities the HOT OpenStreetMap export, the country its geoBoundaries
# outline (gbOpen BLZ ADM0, simplified): the travel time is shown inside it;
# the ferries are the OpenStreetMap ferry routes of the project. Needs GDAL and Node; writes
# site/public/belize/ (committed: < 1 MB).
set -eu
[ "$#" -eq 5 ] || { echo "usage: $0 <travel_time_seconds.tif> <dem.tif> <facilities> <country> <ferries>" >&2; exit 2; }
SITE=$(cd "$(dirname "$0")/.." && pwd)
OUT="$SITE/public/belize"
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
mkdir -p "$OUT"

GRID="-t_srs EPSG:32616 -te 211500 1707500 498000 2095500 -tr 500 500"
# Travel time: the fastest of the cells merged (min), in units of 30 s; 65535 off the region.
gdalwarp -q $GRID -r min -dstnodata -1 "$1" "$TMP/tt.tif"

# Inside the country only: the region of the project reaches across its borders.
ogr2ogr -q -t_srs EPSG:32616 "$TMP/country.gpkg" "$4"
gdal_rasterize -q -burn 1 -at -init 0 -ot Byte -te 211500 1707500 498000 2095500 -tr 500 500 "$TMP/country.gpkg" "$TMP/country.tif"
gdal_translate -q -ot Float32 -of ENVI "$TMP/tt.tif" "$TMP/tt.f32"
gdal_translate -q -of ENVI "$TMP/country.tif" "$TMP/country.u8"
# Elevation, metres.
gdalwarp -q $GRID -r average -dstnodata -9999 "$2" "$TMP/dem.tif"
gdal_translate -q -ot Float32 -of ENVI "$TMP/dem.tif" "$TMP/dem.f32"
# Graticule every 0.5°, as points of the grid.
node "$SITE/scripts/graticule.mjs" > "$TMP/graticule.txt" 2> "$TMP/graticule.counts"
gdaltransform -s_srs EPSG:4326 -t_srs EPSG:32616 -output_xy < "$TMP/graticule.txt" > "$TMP/graticule.utm"
ogr2ogr -q -f CSV -t_srs EPSG:32616 -lco GEOMETRY=AS_XY "$TMP/facilities.csv" "$3"
ogr2ogr -q -f GeoJSON -t_srs EPSG:32616 -simplify 100 -explodecollections -lco COORDINATE_PRECISION=0 "$TMP/ferries.geojson" "$5"
node "$SITE/scripts/pack.mjs" "$TMP" "$OUT"
ls -la "$OUT"
