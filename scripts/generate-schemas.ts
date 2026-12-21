import { mkdir, readFile, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { z } from 'zod/v4';
import { serverConfigurationSchema } from '../src/hoi4_agent_tools/core/configuration.js';
import { operationResultSchema } from '../src/hoi4_agent_tools/mcp/server/result.js';
import {
  decisionInspectRequestSchema,
  impactInspectRequestSchema,
} from '../src/hoi4_agent_tools/schemas/analysis.js';
import {
  GuiAnimationSourceManifestSchema,
  GuiHelperDocumentSchema,
  GuiPreviewScenarioSchema,
} from '../src/hoi4_agent_tools/gui/index.js';
import {
  continuousFocusPaletteSchema,
  focusPlanningSidecarSchema,
  focusTreePlanSchema,
} from '../src/hoi4_agent_tools/schemas/focus.js';
import { geographyModelSchema } from '../src/hoi4_agent_tools/schemas/geography.js';
import { mapOperationSchema } from '../src/hoi4_agent_tools/schemas/map.js';
import {
  mechanicTestRequestSchema,
  packageCheckRequestSchema,
  packageManifestSchema,
  scenarioSuiteSchema,
  scenarioTestRequestSchema,
  sharedScenarioSchema,
} from '../src/hoi4_agent_tools/schemas/scenarios.js';
import { eventFeatureManifestSchema } from '../src/hoi4_agent_tools/schemas/event.js';
import {
  referenceContextRequestSchema,
  referenceReadRequestSchema,
  referenceSearchRequestSchema,
  sourceLookupRequestSchema,
} from '../src/hoi4_agent_tools/schemas/reference.js';
import { scriptValidateRequestSchema } from '../src/hoi4_agent_tools/schemas/script-validation.js';
import {
  errorLogRequestSchema,
  modIndexRequestSchema,
} from '../src/hoi4_agent_tools/schemas/mod-tools.js';
import {
  helperExpansionRequestSchema,
  helperExpansionSummarySchema,
} from '../src/hoi4_agent_tools/schemas/helper-expansion.js';
import {
  customWeightedPoolManifestSchema,
  probabilityAnalysisResultSchema,
  probabilityCompareInputSchema,
  probabilityEvaluateInputSchema,
  probabilityInspectInputSchema,
  probabilityRenderInputSchema,
  probabilityScenarioSetSchema,
  probabilitySequenceInputSchema,
  probabilitySimulateInputSchema,
  probabilitySweepInputSchema,
} from '../src/hoi4_agent_tools/schemas/probability.js';

import { referenceSheetsDocumentSchema } from '../src/hoi4_agent_tools/schemas/reference-sheets.js';

const root = path.resolve(import.meta.dirname, '..');
const output = path.join(root, 'schemas');
const packageJson = JSON.parse(await readFile(path.join(root, 'package.json'), 'utf8')) as {
  version: string;
};
await mkdir(output, { recursive: true });

const schemas: (readonly [string, z.ZodType])[] = [
  ['configuration.schema.json', serverConfigurationSchema],
  ['reference-sheets.schema.json', referenceSheetsDocumentSchema],
  ['impact-inspect-input.schema.json', impactInspectRequestSchema],
  ['decision-inspect-input.schema.json', decisionInspectRequestSchema],
  ['shared-scenario.schema.json', sharedScenarioSchema],
  ['mechanic-test-input.schema.json', mechanicTestRequestSchema],
  ['package-manifest.schema.json', packageManifestSchema],
  ['package-check-input.schema.json', packageCheckRequestSchema],
  ['scenario-suite.schema.json', scenarioSuiteSchema],
  ['scenario-test-input.schema.json', scenarioTestRequestSchema],
  ['focus-plan.schema.json', focusTreePlanSchema],
  ['focus-planning-sidecar.schema.json', focusPlanningSidecarSchema],
  ['continuous-focus-palette.schema.json', continuousFocusPaletteSchema],
  ['gui-helper.schema.json', GuiHelperDocumentSchema],
  ['gui-animation-source.schema.json', GuiAnimationSourceManifestSchema],
  ['gui-scenario.schema.json', GuiPreviewScenarioSchema],
  ['geography-model.schema.json', geographyModelSchema],
  ['map-operation.schema.json', mapOperationSchema],
  ['event-feature-manifest.schema.json', eventFeatureManifestSchema],
  ['reference-context-input.schema.json', referenceContextRequestSchema],
  ['reference-read-input.schema.json', referenceReadRequestSchema],
  ['reference-search-input.schema.json', referenceSearchRequestSchema],
  ['source-lookup-input.schema.json', sourceLookupRequestSchema],
  ['script-validate-input.schema.json', scriptValidateRequestSchema],
  ['error-log-input.schema.json', errorLogRequestSchema],
  ['mod-index-input.schema.json', modIndexRequestSchema],
  ['helper-expansion-request.schema.json', helperExpansionRequestSchema],
  ['helper-expansion-summary.schema.json', helperExpansionSummarySchema],
  ['probability-scenario-set.schema.json', probabilityScenarioSetSchema],
  ['custom-weighted-pool.schema.json', customWeightedPoolManifestSchema],
  ['probability-inspect-input.schema.json', probabilityInspectInputSchema],
  ['probability-evaluate-input.schema.json', probabilityEvaluateInputSchema],
  ['probability-sweep-input.schema.json', probabilitySweepInputSchema],
  ['probability-simulate-input.schema.json', probabilitySimulateInputSchema],
  ['probability-sequence-input.schema.json', probabilitySequenceInputSchema],
  ['probability-compare-input.schema.json', probabilityCompareInputSchema],
  ['probability-render-input.schema.json', probabilityRenderInputSchema],
  ['probability-analysis-result.schema.json', probabilityAnalysisResultSchema],
  ['operation-result.schema.json', operationResultSchema],
];

for (const [name, schema] of schemas) {
  const jsonSchema = z.toJSONSchema(schema, {
    target: 'draft-2020-12',
    io: 'input',
    reused: 'ref',
  });
  await writeFile(
    path.join(output, name),
    `${JSON.stringify(
      {
        $id: `https://github.com/hoops-mccann-dev/hoi4-agent-tools/blob/v${packageJson.version}/schemas/${name}`,
        ...jsonSchema,
      },
      null,
      2,
    )}\n`,
  );
}
