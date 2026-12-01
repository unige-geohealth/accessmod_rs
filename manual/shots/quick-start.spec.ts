import { project, reset } from "./demo";
import { expect, test } from "./base";
import { background, finished } from "../../web/e2e/helpers";

// Quick start: the demo, the land cover merged through the interface, a
// travel time and its map. The accessibility script goes on from its state.
test("quick start", async ({ m }) => {
  const { page, t, text, shot } = m;
  await reset(page.request);

  await page.goto(`/#/${project}/project`);
  await expect(page.locator("aside")).toContainText("Demo");
  await expect(m.right).toBeVisible();
  await page.waitForLoadState("networkidle");
  await page.setViewportSize({ width: 1200, height: 760 });
  await shot("quick-start-window", {
    target: page.locator("body > div").first(),
    marks: [{ frame: page.locator("aside nav").first() }, { frame: m.left }, { frame: m.right }],
  });
  await page.setViewportSize({ width: 1440, height: 1000 });

  // Merge land cover: one addition per tab, then the stack.
  await page.goto(`/#/${project}/toolbox/merge`);
  await expect(page.locator(".tabulator-row").first()).toBeVisible();
  const added = page.getByRole("dialog");
  const add = async (key: string) => {
    await m.button(key).click();
    await expect(added).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(added).toHaveCount(0);
  };
  const tab = (key: string) => page.getByRole("tab", { name: t(key), exact: true });
  const tabs = page.getByRole("tablist").last().getByRole("tab");
  await shot("merge-land-cover", {
    target: [tabs.first(), m.card("toolbox_land_cover_title")],
    marks: [
      { frame: [tabs.first(), tabs.last()] },
      m.field("toolbox_land_cover_select_raster"),
      m.field("toolbox_land_cover_table"),
      m.button("toolbox_land_cover_add_to_stack_btn"),
    ],
  });
  await add("toolbox_land_cover_add_to_stack_btn");
  await tab("toolbox_land_cover_roads_tab").click();
  await expect(page.locator(".tabulator-row").first()).toBeVisible();
  await add("toolbox_land_cover_road_add_btn");
  await tab("toolbox_land_cover_barrier_tab").click();
  for (const layer of [/rivers/, /wetlands/]) {
    await m.choose("toolbox_land_cover_barrier_select_vector", layer);
    await add("toolbox_land_cover_barrier_add_btn");
  }
  await tab("toolbox_land_cover_merge_tab").click();
  await page.getByLabel(t("toolbox_land_cover_merge_tag")).fill("merged");
  await expect(page.getByText(t("analysis.valid"))).toBeVisible({ timeout: 30_000 });
  const stack = page.getByRole("list", { name: t("toolbox_land_cover_merge_items_to_use") });
  // Barriers at the top close everything: below the roads, roads cross them.
  const items = stack.getByRole("listitem");
  await shot("merge-order", { target: stack, drag: { from: items.nth(1), to: items.nth(4) } });
  for (let i = 0; i < 2; i++) {
    for (let step = 0; step < 3; step++) {
      const barrier = items.nth(1 - i + step);
      await barrier.focus();
      await barrier.press("Alt+ArrowDown");
    }
  }
  await expect(items.first()).toContainText("1001");
  await expect(page.getByText(t("analysis.valid"))).toBeVisible({ timeout: 30_000 });
  await shot("merge-stack", {
    target: [m.card("toolbox_land_cover_merge_title"), m.card("analysis_validation_title"), m.right],
    marks: [{ frame: stack }, m.field("toolbox_land_cover_merge_tag"), m.button("toolbox_land_cover_merge_btn")],
  });
  const started = page.waitForResponse((r) => r.url().includes("/api/commands/run.start"));
  await m.button("toolbox_land_cover_merge_btn").click();
  const run = (await (await started).json()) as { id: number };
  await background(page);
  await finished(page.request, project, run.id);
  await expect(text("toolbox_land_cover_merge_title")).toBeVisible();
});
