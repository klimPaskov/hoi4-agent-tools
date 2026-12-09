import { publicArtifactLink } from '../core/artifacts.js';
import type { Diagnostic } from '../core/diagnostics.js';
import { setInlineFilesScanned, type ToolResultImage } from '../core/operation-result.js';
import { emptyServiceResult, ServiceError, type ServiceResult } from '../core/result.js';
import type { ScriptedGuiStudio } from '../gui/studio.js';
import type { EventRenderServiceInput, EventChainViewer } from './service.js';
import { buildEventWindowModel, EVENT_WINDOW_FIDELITY_NOTE } from './window.js';

export interface EventWindowExecution {
  result: ServiceResult<unknown>;
  sourceRevision: string;
  /** The cropped window as an inline image beside the structured data. */
  images: readonly ToolResultImage[];
}

/** GUI findings about the picture sprite become event findings the agent can act on. */
function pictureDiagnostics(
  guiDiagnostics: readonly Diagnostic[],
  pictureSprite: string | undefined,
  eventId: string,
): Diagnostic[] {
  if (pictureSprite === undefined) return [];
  return guiDiagnostics
    .filter(
      ({ code, message }) =>
        (code === 'GUI_SPRITE_MISSING' || code === 'GUI_REFERENCE_UNRESOLVED_PARTIAL') &&
        message.includes(pictureSprite),
    )
    .map((diagnostic) => ({
      code: 'EVENT_WINDOW_PICTURE_SPRITE_MISSING',
      severity: 'warning' as const,
      category: 'reference' as const,
      message: `Picture ${pictureSprite} of event ${eventId} is not defined by any scanned .gfx file, so the window shows no picture.`,
      details: { picture: pictureSprite, guiCode: diagnostic.code },
    }));
}

/** Render the popup a player sees for one event, offline, by the GUI renderer. */
export async function renderEventWindow(
  viewer: EventChainViewer,
  studio: ScriptedGuiStudio,
  input: EventRenderServiceInput,
): Promise<EventWindowExecution> {
  if (input.selector?.kind !== 'event')
    throw new ServiceError(
      'EVENT_WINDOW_SELECTOR_REQUIRED',
      'The window view renders one event. Pass selector {"kind":"event","eventId":"..."}.',
    );
  const { eventId } = input.selector;
  const { graph, definition } = await viewer.windowDefinition({
    workspaceId: input.workspaceId,
    eventId,
    ...(input.refresh === undefined ? {} : { refresh: input.refresh }),
    ...(input.principal === undefined ? {} : { principal: input.principal }),
    ...(input.signal === undefined ? {} : { signal: input.signal }),
  });
  if (definition.hidden)
    throw new ServiceError(
      'EVENT_WINDOW_HIDDEN_BLOCKED',
      `Event ${eventId.slice(0, 256)} is hidden (hidden or hide_window), so the game opens no window for it and there is nothing to render.`,
      { eventId: eventId.slice(0, 256) },
    );
  const model = buildEventWindowModel(definition);
  const unavailable = (): ServiceError =>
    new ServiceError(
      'EVENT_WINDOW_GUI_UNAVAILABLE',
      `No scanned interface file defines ${model.windowName}. The window comes from the game's interface/eventwindow.gui, so configure the game folder for this workspace.`,
      { windowName: model.windowName },
    );
  const rendered = await studio
    .renderAndStore({
      generatedScenarios: { enabled: false },
      workspaceId: input.workspaceId,
      windowName: model.windowName,
      scenario: model.scenario,
      ...(input.principal === undefined ? {} : { principal: input.principal }),
      ...(input.signal === undefined ? {} : { signal: input.signal }),
    })
    .catch((error: unknown) => {
      throw error instanceof ServiceError && error.code === 'GUI_WINDOW_NOT_FOUND'
        ? unavailable()
        : error;
    });
  // A workspace without the game folder or a mod copy of interface/eventwindow.gui renders an
  // empty scene and a GUI_WINDOW_MISSING finding. Say what is missing instead of an empty image.
  if (rendered.validation.diagnostics.some(({ code }) => code === 'GUI_WINDOW_MISSING'))
    throw unavailable();
  const cropped = rendered.render.images.find(({ variant }) => variant === 'cropped');
  const full = rendered.render.images.find(({ variant }) => variant === 'full');
  const image = cropped ?? full;
  const pictureFindings = pictureDiagnostics(
    rendered.validation.diagnostics,
    model.pictureSprite,
    eventId,
  );
  // The GUI renderer also lints the window's layout, which is vanilla's and not the modder's to
  // change, and reports the missing picture sprite in its own words. Neither belongs here.
  const guiFindings = rendered.validation.diagnostics.filter(
    ({ code, category, message }) =>
      category !== 'layout' &&
      category !== 'design' &&
      !(pictureFindings.length > 0 && code === 'GUI_SPRITE_MISSING') &&
      !(
        pictureFindings.length > 0 &&
        code === 'GUI_INVALID_SIZE' &&
        message.startsWith('event_picture ')
      ),
  );
  const omittedGuiFindings = rendered.validation.diagnostics.length - guiFindings.length;
  const diagnostics: Diagnostic[] = [...pictureFindings, ...model.diagnostics, ...guiFindings];
  const result = emptyServiceResult(input.workspaceId, {
    view: 'window' as const,
    eventId,
    eventType: definition.eventType,
    windowName: model.windowName,
    revision: graph.revision,
    scenarioId: rendered.render.scene.scenario.id,
    optionCount: definition.options.length,
    ...(model.pictureSprite === undefined ? {} : { picture: model.pictureSprite }),
    ...(image === undefined ? {} : { width: image.width, height: image.height }),
    offlineRepresentation: true as const,
    fidelityNote: EVENT_WINDOW_FIDELITY_NOTE,
    approximations: model.approximations,
    omittedGuiFindings,
    fidelityCounts: Object.fromEntries(
      Object.entries(rendered.render.fidelity).map(([key, values]) => [key, values.length]),
    ),
  });
  result.code = 'EVENT_WINDOW_RENDERED';
  setInlineFilesScanned(result, rendered.filesScanned);
  result.diagnostics = diagnostics.slice(0, 100);
  result.artifacts = rendered.artifacts.map(publicArtifactLink);
  return {
    result,
    sourceRevision: graph.revision,
    images:
      image === undefined
        ? []
        : [{ data: image.png.toString('base64'), mimeType: 'image/png' as const }],
  };
}
