import type { McpServer } from '@modelcontextprotocol/sdk/server/mcp.js';
import type { CoreEngine } from '../../core/engine.js';
import { strictOperationResultSchema } from '../server/result.js';
import { countryWriteDataSchema, countryWriteRequestSchema } from '../../schemas/country-write.js';
import type { ServerContext } from '../server/base-tools.js';
import { registerLegacyTaskTools } from '../server/legacy-task-tools.js';
import type { TaskToolDefinition } from '../server/task-tool-definition.js';

export const countryWriteTaskTools = [
  {
    name: 'hoi4.country_write',
    title: 'Add, update or remove a country',
    description:
      'Add, update or remove one mod country in one write: tag line, country file, colors.txt, history, localisation names and an optional bookmark entry. add needs name, graphicalCulture, color and history; update changes only what is given; remove refuses while mod files name the tag. Warns about missing flags or text. apply false returns diffs. Example: {"operation":"update","tag":"ABC","history":{"capital":5,"stability":0.6},"apply":false}',
    inputSchema: countryWriteRequestSchema,
    outputSchema: strictOperationResultSchema(countryWriteDataSchema),
    annotations: {
      readOnlyHint: false,
      destructiveHint: true,
      idempotentHint: false,
      openWorldHint: false,
    },
  },
] satisfies readonly TaskToolDefinition[];

export function registerCountryWriteTools(
  server: McpServer,
  _engine: CoreEngine,
  _context: ServerContext,
): void {
  registerLegacyTaskTools(server, countryWriteTaskTools);
}
