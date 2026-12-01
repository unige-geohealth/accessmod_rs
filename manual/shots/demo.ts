// The demo project, taken to a given point of the manual through the API.
import type { APIRequestContext } from "@playwright/test";
import { command, finished, importFile } from "../../web/e2e/helpers";

export const project = "demo";

/** Speeds of the exercises (walking off the roads, motorized on them). */
const SCENARIO = `class,label,speed,mode
1,Built_area,5,WALKING
2,Low_dense_vegetation,4,WALKING
3,Dense_vegetation,2,WALKING
1001,Main road,80,MOTORIZED
1002,Secondary road,60,MOTORIZED
1003,Tertiary road,40,MOTORIZED
`;

/** The demo as it was built: no job, no result. */
export const reset = (request: APIRequestContext) => command(request, "demo.reset", {});

/** A merged land cover [merged] and a scenario table [walk motor]. */
export async function merged(request: APIRequestContext) {
  const run = await command<{ id: number }>(request, "run.start", {
    project,
    analysis: "merge-land-cover",
    tags: ["merged"],
    document: {
      schema_version: 1,
      dem: "datasets/1.tif",
      stack: [
      { type: "road", path: "datasets/8.fgb", class_field: "class_n", label_field: "label" },
            { type: "barrier", path: "datasets/4.fgb" },
        { type: "barrier", path: "datasets/5.fgb" },
      { type: "land_cover", path: "datasets/2.tif" },
      ],
      clean_bridges: true,
    },
  });
  await finished(request, project, run.id);
  await importFile(request, project, "tScenario", ["walk", "motor"], "scenario.csv", SCENARIO);
}
