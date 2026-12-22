import { McpServer } from '@modelcontextprotocol/sdk/server/mcp.js';
import { fileURLToPath } from 'node:url';
import type { CoreEngine } from '../../core/engine.js';
import { PACKAGE_NAME, PACKAGE_VERSION } from '../../version.js';
import type { ServerContext } from './base-tools.js';
import { registerCharacterWriteTools } from '../tools/character-write.js';
import { registerCommonWriteTools } from '../tools/common-write.js';
import { registerCountryWriteTools } from '../tools/country-write.js';
import { registerDecisionWriteTools } from '../tools/decision-write.js';
import { registerDoctrineWriteTools } from '../tools/doctrine-write.js';
import { registerTechWriteTools } from '../tools/tech-write.js';
import { registerEventWriteTools } from '../tools/event-write.js';
import { registerFocusTools } from '../tools/focus.js';
import { registerGuiTools } from '../tools/gui.js';
import { registerIdeaWriteTools } from '../tools/idea-write.js';
import { registerOobWriteTools } from '../tools/oob-write.js';
import { registerLocalisationWriteTools } from '../tools/localisation-write.js';
import { registerMapTools } from '../tools/map.js';
import { registerReferenceTools } from '../tools/reference.js';
import { registerEventTools } from '../tools/event.js';
import { registerAnalysisTools } from '../tools/analysis.js';
import { registerTechnologyTools } from '../tools/technology.js';
import { registerProbabilityTools } from '../tools/probability.js';
import { registerJobTools } from '../tools/job.js';
import { registerMcpResources } from '../resources/register.js';
import { installRequestLifecycle } from './request-lifecycle.js';
import { PersistentJobTaskStore } from './job-task-store.js';
import { SERVER_INSTRUCTIONS } from './instructions.js';
import { releaseIdleWorkers } from '../../core/operation-tasks.js';
import { profileInstructions, resolveProfiles } from './tool-profiles.js';

export { SERVER_INSTRUCTIONS } from './instructions.js';

export function createMcpServer(engine: CoreEngine, context: ServerContext = {}): McpServer {
  let serverContext: ServerContext = context;
  const taskStore = new PersistentJobTaskStore(engine, () => serverContext);
  const server = new McpServer(
    {
      name: PACKAGE_NAME,
      version: PACKAGE_VERSION,
      websiteUrl: 'https://github.com/hoops-mccann-dev/hoi4-agent-tools',
    },
    {
      capabilities: {
        logging: {},
        tasks: { list: {}, cancel: {}, requests: { tools: { call: {} } } },
      },
      instructions:
        SERVER_INSTRUCTIONS +
        (profileInstructions(resolveProfiles(engine.resolver.config().profiles)) ?? ''),
      taskStore,
    },
  );
  installRequestLifecycle(server, engine);
  // Warm job workers outlive single calls, not the client session that used them.
  const previousOnClose = server.server.onclose;
  server.server.onclose = () => {
    previousOnClose?.();
    void releaseIdleWorkers(engine);
  };
  serverContext = {
    ...context,
    resolveCurrentWorkspaceId: async (signal) => {
      const capabilities = server.server.getClientCapabilities();
      if (capabilities?.roots === undefined) {
        return engine.resolver.resolveCurrentWorkspaceId(context.principal);
      }
      const listed = await server.server.listRoots(
        undefined,
        signal === undefined ? undefined : { signal },
      );
      const rootPaths = listed.roots.flatMap(({ uri }) => {
        try {
          const parsed = new URL(uri);
          return parsed.protocol === 'file:' ? [fileURLToPath(parsed)] : [];
        } catch {
          return [];
        }
      });
      return engine.resolver.resolveClientWorkspaceId(rootPaths, context.principal);
    },
  };
  registerFocusTools(server, engine, serverContext);
  registerGuiTools(server, engine, serverContext);
  registerMapTools(server, engine, serverContext);
  registerLocalisationWriteTools(server, engine, serverContext);
  registerIdeaWriteTools(server, engine, serverContext);
  registerOobWriteTools(server, engine, serverContext);
  registerCharacterWriteTools(server, engine, serverContext);
  registerCountryWriteTools(server, engine, serverContext);
  registerEventWriteTools(server, engine, serverContext);
  registerDecisionWriteTools(server, engine, serverContext);
  registerTechWriteTools(server, engine, serverContext);
  registerDoctrineWriteTools(server, engine, serverContext);
  registerCommonWriteTools(server, engine, serverContext);
  registerReferenceTools(server, engine, serverContext);
  registerEventTools(server);
  registerAnalysisTools(server);
  registerTechnologyTools(server);
  registerProbabilityTools(server);
  registerJobTools(server, engine, serverContext);
  registerMcpResources(server, engine, serverContext);
  return server;
}
