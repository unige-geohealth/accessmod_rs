# TODO

Decisions taken, not implemented yet. Remove an entry when it is done.

## Archives: readable file names ([#4](https://github.com/unige-geohealth/accessmod_rs/issues/4))

Decided on 2026-12-01, after 6.0.0-alpha.6. Today an archive (Data › Archive)
keeps the project paths (`datasets/3.tif`), which say nothing to its reader.

**Choice**: one flat file per dataset, `<class>__<tags>.<ext>`, tags joined by
`_`: `vExclusion__test_maputo.fgb`, `rTravelTime__demo.tif`. No translated
label, no option.

Why:

- It is the internal name of AccessMod 5 layers (`vFacility__demo`): known to
  its users, the same in every language.
- Class and tags are unique in a project: no identifier in the name, unlike
  the `_d3` / `_r7` suffixes of the abandoned `feat/export-names`.
- The class prefix gives the type (`rExclusion`, `vExclusion`, `tExclusion`).
- No "job ready" checkbox: the archived jobs read the new names, so an archive
  is readable and replays. Two modes would double the cases to test.

To do:

- Rewrite the dataset paths of the archived jobs (`rename_paths` of
  `feat/export-names` is reusable); keep the test that a replay gives
  byte-identical outputs. `manifest.json` keeps id, class, tags and file.
- Tags keep their case: names equal but for the case (`rDem__Test`,
  `rDem__test`) get a suffix, or they overwrite each other when extracted on
  Windows and macOS.
- Same name for a table download (today one `_`: `tZonalStat_demo.csv`).
- Note in the release: a script reading `datasets/3.tif` in an archive breaks.

Later, apart: a metadata file beside each dataset (as AccessMod 5
`_report.txt` / `_info.txt`), from the stored summaries; an option that
reproduces the AccessMod 5 export exactly (a directory per dataset, formats,
units, label language to decide).
