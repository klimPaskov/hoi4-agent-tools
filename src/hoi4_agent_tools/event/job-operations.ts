import { z } from 'zod/v4';
import type { CoreEngine } from '../core/engine.js';
import { idleCacheLifetime } from '../core/idle-cache-lifetime.js';
import type { JobOperations } from '../core/job-executor.js';
import { errorResult, toolResult, type ToolResultImage } from '../core/operation-result.js';
import { ServiceError, type ServiceResult } from '../core/result.js';
import { eventInspectRequestSchema, eventRenderRequestSchema } from '../schemas/event.js';
import {
  inspectOrCompareEvents,
  renderEvents,
  normalizeEventInspectionRequest,
  normalizeEventRenderRequest,
} from './operations.js';
import { ScriptedGuiStudio } from '../gui/studio.js';
import { EventChainViewer } from './service.js';
import { renderEventWindow } from './window-operations.js';

const wireResult = z.record(z.string(), z.json());

/** An event result, with inline images that travel beside the structured data. */
interface EventExecution {
  result: ServiceResult<unknown>;
  sourceRevision?: string;
  images?: readonly ToolResultImage[];
}

/** Registers typed event operations without invoking transport handlers. */
export function registerEventJobs(operations: JobOperations, engine: CoreEngine): void {
  const viewer = new EventChainViewer(engine);
  const studio = new ScriptedGuiStudio(engine);
  const lifetime = idleCacheLifetime(engine, () => {
    viewer.clearCaches();
    studio.clearCaches();
  });
  function register<Input extends { workspaceId: string }, Request extends { workspaceId: string }>(
    name: string,
    schema: z.ZodType<Input>,
    normalize: (input: unknown) => Request,
    execute: (viewer: EventChainViewer, input: Request) => Promise<EventExecution>,
    message: string,
  ): void {
    operations.registerRead(name, schema, async (input, context) => {
      const release = lifetime.begin();
      try {
        if (input.workspaceId !== 'current' && input.workspaceId !== context.workspaceId)
          throw new ServiceError(
            'JOB_ARGUMENT_SCOPE_MISMATCH',
            'The request workspace does not match the authorized job workspace',
          );
        await context.progress({ completed: 0, total: 3, message });
        const execution = await execute(viewer, {
          ...normalize(input),
          workspaceId: context.workspaceId,
          ...(context.principal === undefined ? {} : { principal: context.principal }),
          signal: context.signal,
        });
        await context.progress({ completed: 3, total: 3, message: 'Event operation complete' });
        const { result } = execution;
        const wire = wireResult.parse(
          JSON.parse(
            JSON.stringify(
              toolResult(
                result,
                execution.images === undefined ? {} : { images: execution.images },
              ),
            ),
          ) as unknown,
        );
        const revision =
          result.data !== null &&
          typeof result.data === 'object' &&
          'revision' in result.data &&
          typeof result.data.revision === 'string'
            ? result.data.revision
            : result.data !== null &&
                typeof result.data === 'object' &&
                'afterRevision' in result.data &&
                typeof result.data.afterRevision === 'string'
              ? result.data.afterRevision
              : undefined;
        if (revision !== undefined) await context.stageResult(wire, { sourceRevision: revision });
        return wire;
      } catch (error) {
        if (context.signal.aborted) throw error;
        return wireResult.parse(
          JSON.parse(JSON.stringify(errorResult(error, context.workspaceId))) as unknown,
        );
      } finally {
        release();
      }
    });
  }
  register(
    'hoi4.event_inspect',
    eventInspectRequestSchema,
    normalizeEventInspectionRequest,
    async (events, request) => ({ result: await inspectOrCompareEvents(events, request) }),
    'Analyzing event chain',
  );
  register(
    'hoi4.event_render',
    eventRenderRequestSchema,
    normalizeEventRenderRequest,
    async (events, request) =>
      request.view === 'window'
        ? renderEventWindow(events, studio, request)
        : { result: await renderEvents(events, request) },
    'Rendering event-chain view',
  );
}
