import type { McpServer } from '@modelcontextprotocol/sdk/server/mcp.js';
import type { CoreEngine } from '../../core/engine.js';
import { strictOperationResultSchema } from '../server/result.js';
import { commonWriteDataSchema, commonWriteRequestSchema } from '../../schemas/common-write.js';
import type { ServerContext } from '../server/base-tools.js';
import { registerLegacyTaskTools } from '../server/legacy-task-tools.js';
import type { TaskToolDefinition } from '../server/task-tool-definition.js';

export const commonWriteTaskTools = [
  {
    name: 'hoi4.common_write',
    title: 'Add, replace or remove a balance of power, AI strategy, AI strategy plan or on_action',
    description:
      'Add, replace or remove one definition in a mod common file, touching only that block: kind bop, ai_strategy, ai_strategy_plan or on_action. body is raw script, the text between the braces; it must parse and is written as given. on_action add appends to the key; blockIndex picks one child block. apply false returns the diff. A bop whose ranges do not cover -1 to 1 once is refused. Example: {"kind":"ai_strategy","operation":"remove","id":"my_strategy"}',
    inputSchema: commonWriteRequestSchema,
    outputSchema: strictOperationResultSchema(commonWriteDataSchema),
    annotations: {
      readOnlyHint: false,
      destructiveHint: true,
      idempotentHint: false,
      openWorldHint: false,
    },
  },
] satisfies readonly TaskToolDefinition[];

export function registerCommonWriteTools(
  server: McpServer,
  _engine: CoreEngine,
  _context: ServerContext,
): void {
  registerLegacyTaskTools(server, commonWriteTaskTools);
}
