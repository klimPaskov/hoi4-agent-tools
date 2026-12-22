import type { McpServer } from '@modelcontextprotocol/sdk/server/mcp.js';
import type { CoreEngine } from '../../core/engine.js';
import { strictOperationResultSchema } from '../server/result.js';
import { oobWriteDataSchema, oobWriteRequestSchema } from '../../schemas/oob-write.js';
import type { ServerContext } from '../server/base-tools.js';
import { registerLegacyTaskTools } from '../server/legacy-task-tools.js';
import type { TaskToolDefinition } from '../server/task-tool-definition.js';

export const oobWriteTaskTools = [
  {
    name: 'hoi4.oob_write',
    title: 'Add, replace or remove an order-of-battle block',
    description:
      'Add, replace or remove one division_template, division, fleet or air_wings block of a mod history/units file, touching only that block. kind picks the block; add and replace take it typed; replace and remove find it with target (a division: select). Checks ids against the mod and reports template combat width. wireOob with country sets the oob line. Example: {"operation":"add","kind":"division","division":{"template":"Infantry Division","location":1234}}',
    inputSchema: oobWriteRequestSchema,
    outputSchema: strictOperationResultSchema(oobWriteDataSchema),
    annotations: {
      readOnlyHint: false,
      destructiveHint: true,
      idempotentHint: false,
      openWorldHint: false,
    },
  },
] satisfies readonly TaskToolDefinition[];

export function registerOobWriteTools(
  server: McpServer,
  _engine: CoreEngine,
  _context: ServerContext,
): void {
  registerLegacyTaskTools(server, oobWriteTaskTools);
}
