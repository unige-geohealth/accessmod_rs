import { finished } from "../../web/e2e/helpers";
import { expect, test } from "./base";
import { merged, project, reset } from "./demo";

test("accessibility", async ({ m }) => {
  const { page, t, field, button, card, shot } = m;
  await reset(page.request);
  await merged(page.request);

  await page.goto(`/#/${project}/analysis/accessibility`);
  await button("analysis_travel_scenario_import_selected_table").click();
  const rows = page.locator(".tabulator-row");
  await expect(rows.filter({ hasText: "1001" }).first()).toContainText("80");
  const facilities = page.locator(".am-table", { hasText: "amOnBarrier" });
  await expect(facilities.locator(".tabulator-row").first()).toBeVisible();
  await page.getByRole("radio", { name: t("analysis_settings_anisotropic"), exact: true }).check();
  await page.getByRole("radio", { name: t("analysis_settings_travel_to_hf"), exact: true }).check();
  await page.getByLabel(t("analysis_settings_max_travel_time"), { exact: true }).fill("120");
  await page.getByLabel(t("analysis_settings_add_tag")).fill("walk 120");
  await expect(page.getByText(t("analysis.valid"))).toBeVisible({ timeout: 30_000 });

  await shot("accessibility-inputs", {
    target: card("analysis_data_input_title"),
    marks: [
      field("analysis_select_merged_lc_raster"),
      field("analysis_select_scenario_table"),
      field("analysis_select_health_facility_vector"),
      field("analysis_select_health_facility_id_field"),
    ],
  });
  await shot("accessibility-settings", {
    target: [card("analysis_settings_title"), card("analysis_validation_title")],
    marks: [
      m.text("analysis_settings_type"),
      m.text("analysis_settings_travel_direction"),
      page.getByRole("checkbox", { name: t("analysis_settings_knight_move") }),
      field("analysis_settings_max_travel_time"),
      m.text("analysis_settings_add_tag"),
      { frame: page.locator("div:has(> b [data-amt-id='srv_analysis_accessibility_validation_output_dataset'])").last() },
      button("analysis_validation_compute_btn"),
    ],
  });
  const processed = page.locator(".am-table", { hasText: "Built_area" }).first();
  await shot("accessibility-scenario", {
    target: [m.text("analysis_travel_scenario_processed"), processed],
    marks: [
      { frame: button("analysis_travel_scenario_import_selected_table"), corner: "right" },
      { frame: [processed.locator(".tabulator-cell[tabulator-field=speed]").first(), processed.locator(".tabulator-cell[tabulator-field=mode]").last()] },
    ],
  });
  await shot("accessibility-facilities", {
    target: [m.text("analysis_facility_selected_facilities"), facilities],
  });

  const started = page.waitForResponse((r) => r.url().includes("/api/commands/run.start"));
  await button("analysis_validation_compute_btn").click();
  const run = (await (await started).json()) as { id: number };
  await finished(page.request, project, run.id);
  const ended = page.getByRole("dialog").filter({ hasText: t("jobs.status_done") });
  await expect(ended).toBeVisible();
  await shot("accessibility-done", { target: ended, dialog: true });
  await ended.getByRole("button", { name: t("job_panel.close"), exact: true }).click();

  // The travel time on the interactive map.
  await page.goto(`/#/${project}/toolbox/map`);
  await expect(page.locator(".am-map canvas")).toBeVisible();
  await m.choose("map.reference_raster", new RegExp(`${t("class.rTravelTime")} \\[walk 120\\]`));
  await page.waitForLoadState("networkidle");
  await page.waitForTimeout(2000);
  await shot("accessibility-map", { target: page.locator(".am-map").first() });
});
