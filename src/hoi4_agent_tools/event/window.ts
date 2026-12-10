import type { Diagnostic } from '../core/diagnostics.js';
import {
  assignments,
  childBlocks,
  firstScalar,
  type BlockNode,
  type SourceValue,
} from '../core/source/index.js';
import type { EventType } from './model.js';

/**
 * Event window preview: the popup a player sees for one event, drawn by the GUI renderer from the
 * vanilla `interface/eventwindow.gui` and a scenario built from the event's own source. The result
 * is an offline representation, never an in-game capture.
 */

export type EventWindowName =
  'EventWindow' | 'EventWindow_News' | 'EventWindow_leader' | 'EventWindow_Operative';

export interface EventWindowChoice {
  windowName: EventWindowName;
  /** Whether the vanilla window has an `event_picture` icon the event's `picture` replaces. */
  hasPicture: boolean;
  /** The container the window's `options_grid` instantiates for each option. */
  optionTemplate: 'event_option_entry';
}

/** Event type to vanilla window, as `interface/eventwindow.gui` defines them. */
export function chooseEventWindow(type: EventType): EventWindowChoice {
  switch (type) {
    case 'news_event':
      return {
        windowName: 'EventWindow_News',
        hasPicture: true,
        optionTemplate: 'event_option_entry',
      };
    case 'unit_leader_event':
      return {
        windowName: 'EventWindow_leader',
        hasPicture: false,
        optionTemplate: 'event_option_entry',
      };
    case 'operative_leader_event':
      return {
        windowName: 'EventWindow_Operative',
        hasPicture: false,
        optionTemplate: 'event_option_entry',
      };
    case 'country_event':
    case 'state_event':
      return { windowName: 'EventWindow', hasPicture: true, optionTemplate: 'event_option_entry' };
  }
}

export interface EventWindowText {
  key: string;
  /** The block that carries it has a `trigger`, so the game picks it only when that holds. */
  conditional: boolean;
}

export interface EventWindowOption {
  /** The `name` localisation key; undefined when the option has none. */
  nameKey?: string;
  /** The option has a `trigger`, so the game may not offer it. */
  conditional: boolean;
}

/** Everything the window shows, read from one event's source block. */
export interface EventWindowDefinition {
  eventId: string;
  eventType: EventType;
  hidden: boolean;
  titles: EventWindowText[];
  descriptions: EventWindowText[];
  picture?: string;
  options: EventWindowOption[];
}

function textCandidates(block: BlockNode, field: string): EventWindowText[] {
  const found: EventWindowText[] = [];
  for (const assignment of assignments(block)) {
    if (assignment.key.value.toLowerCase() !== field) continue;
    const { value } = assignment;
    if (value.type === 'scalar') {
      found.push({ key: value.value, conditional: false });
      continue;
    }
    const text = firstScalar(value, 'text');
    if (text === undefined) continue;
    found.push({ key: text.value, conditional: childBlocks(value, 'trigger').length > 0 });
  }
  return found;
}

function scalarOf(value: SourceValue | undefined): string | undefined {
  return value?.type === 'scalar' ? value.value : undefined;
}

/** Read the window-relevant fields of one parsed `*_event` block. */
export function eventWindowDefinition(
  eventBlock: BlockNode,
  eventId: string,
  eventType: EventType,
): EventWindowDefinition {
  const hidden =
    firstScalar(eventBlock, 'hidden')?.value === 'yes' ||
    firstScalar(eventBlock, 'hide_window')?.value === 'yes';
  const picture = scalarOf(assignments(eventBlock, 'picture')[0]?.value);
  return {
    eventId,
    eventType,
    hidden,
    titles: textCandidates(eventBlock, 'title'),
    descriptions: textCandidates(eventBlock, 'desc'),
    ...(picture === undefined ? {} : { picture }),
    options: childBlocks(eventBlock, 'option').map((option) => {
      const nameKey = scalarOf(assignments(option, 'name')[0]?.value);
      return {
        ...(nameKey === undefined ? {} : { nameKey }),
        conditional: childBlocks(option, 'trigger').length > 0,
      };
    }),
  };
}

export interface EventWindowModel {
  windowName: EventWindowName;
  /** A GUI preview scenario for `hoi4.gui_render` internals (`GuiStudioRenderInput.scenario`). */
  scenario: Record<string, unknown>;
  /** Plain-language list of what this preview does not reproduce for this event. */
  approximations: string[];
  /** Findings about the event itself, as diagnostics. */
  diagnostics: Diagnostic[];
  /** Sprite named by the event's `picture`, when the window shows one. */
  pictureSprite?: string;
}

/** What the engine does at runtime that the offline GUI model cannot reproduce. */
export const EVENT_WINDOW_FIDELITY_NOTE =
  'Offline representation drawn by the GUI renderer from the event window source, not an in-game capture. ' +
  'The engine stretches the description section to fit the text and positions the options dynamically. ' +
  'This preview keeps the window at its source layout, so a long description or many options can sit ' +
  'differently in the game. Leader and operative portraits and agency logos show their default art.';

function finding(
  code: string,
  severity: Diagnostic['severity'],
  message: string,
  details?: Record<string, unknown>,
): Diagnostic {
  return {
    code,
    severity,
    category: 'rendering',
    message,
    ...(details === undefined ? {} : { details }),
  };
}

function chosenText(
  candidates: readonly EventWindowText[],
  field: 'title' | 'desc',
  eventId: string,
  approximations: string[],
  diagnostics: Diagnostic[],
): string | undefined {
  if (candidates.length === 0) return undefined;
  const unconditional = candidates.find(({ conditional }) => !conditional);
  const chosen = unconditional ?? candidates[0]!;
  const skipped = candidates.filter((candidate) => candidate !== chosen);
  if (skipped.length > 0 || chosen.conditional) {
    const alternatives = skipped.map(({ key }) => key);
    const message = `${field} of ${eventId} has ${candidates.length} variants with triggers; the preview shows ${chosen.key}${chosen.conditional ? ' although its trigger is not evaluated' : ' (the first without a trigger)'}.`;
    approximations.push(message);
    diagnostics.push(
      finding('EVENT_WINDOW_TEXT_VARIANT_APPROXIMATED', 'info', message, {
        field,
        shown: chosen.key,
        alternatives: alternatives.slice(0, 20),
      }),
    );
  }
  return chosen.key;
}

/** Build the GUI scenario for one event, reporting every choice that is an approximation. */
export function buildEventWindowModel(definition: EventWindowDefinition): EventWindowModel {
  const choice = chooseEventWindow(definition.eventType);
  const approximations: string[] = [];
  const diagnostics: Diagnostic[] = [];
  const values: Record<string, string> = {};
  const visibility: Record<string, boolean> = {};
  const title = chosenText(
    definition.titles,
    'title',
    definition.eventId,
    approximations,
    diagnostics,
  );
  if (title !== undefined) values['Title.text'] = title;
  else
    diagnostics.push(
      finding('EVENT_WINDOW_TITLE_MISSING', 'warning', `Event ${definition.eventId} has no title.`),
    );
  const description = chosenText(
    definition.descriptions,
    'desc',
    definition.eventId,
    approximations,
    diagnostics,
  );
  if (description !== undefined) values['Description.text'] = description;
  else
    diagnostics.push(
      finding('EVENT_WINDOW_DESC_MISSING', 'warning', `Event ${definition.eventId} has no desc.`),
    );
  let pictureSprite: string | undefined;
  if (choice.hasPicture) {
    if (definition.picture === undefined) {
      visibility.event_picture = false;
      diagnostics.push(
        finding(
          'EVENT_WINDOW_PICTURE_MISSING',
          'info',
          `Event ${definition.eventId} has no picture, so the preview leaves the picture out. The game shows its default picture.`,
        ),
      );
      approximations.push(
        'No picture: the game shows its default picture, the preview shows none.',
      );
    } else {
      values['event_picture.image'] = definition.picture;
      pictureSprite = definition.picture;
    }
  } else if (definition.picture !== undefined) {
    approximations.push(
      `The ${choice.windowName} window has no event picture, so picture ${definition.picture} is not drawn.`,
    );
  }
  const rows = definition.options.map((option, index) => {
    const row: Record<string, string | number | boolean> = {
      id: String(index + 1),
      entryContainer: choice.optionTemplate,
    };
    if (option.nameKey === undefined) {
      row['Name.text'] = '';
      diagnostics.push(
        finding(
          'EVENT_WINDOW_OPTION_NAME_MISSING',
          'warning',
          `Option ${index + 1} of ${definition.eventId} has no name. The game uses its own default text, which this preview leaves empty.`,
          { option: index + 1 },
        ),
      );
    } else row['Name.text'] = option.nameKey;
    return row;
  });
  if (definition.options.length === 0)
    diagnostics.push(
      finding(
        'EVENT_WINDOW_OPTIONS_MISSING',
        'warning',
        `Event ${definition.eventId} has no option. The game adds a default option.`,
      ),
    );
  if (definition.options.some(({ conditional }) => conditional)) {
    const message =
      'Some options have a trigger. The preview lists every option; the game shows only those whose trigger holds.';
    approximations.push(message);
    diagnostics.push(finding('EVENT_WINDOW_OPTION_TRIGGERS_NOT_EVALUATED', 'info', message));
  }
  approximations.push(
    'Description height and option positions follow the window source layout; the engine stretches the description section to fit its text and positions the options dynamically.',
  );
  return {
    windowName: choice.windowName,
    scenario: {
      id: definition.eventId.replace(/[^A-Za-z0-9._-]/gu, '_').replace(/^[^A-Za-z0-9]+/u, 'e'),
      values,
      visibility,
      lists: { options_grid: rows },
    },
    approximations,
    diagnostics,
    ...(pictureSprite === undefined ? {} : { pictureSprite }),
  };
}
