import { describe, expect, it } from 'vitest';
import {
  assignments,
  firstScalar,
  parseClausewitz,
} from '../../src/hoi4_agent_tools/core/source/index.js';
import type { EventType } from '../../src/hoi4_agent_tools/event/model.js';
import {
  buildEventWindowModel,
  chooseEventWindow,
  eventWindowDefinition,
} from '../../src/hoi4_agent_tools/event/window.js';

function definitionOf(source: string, eventId: string) {
  const document = parseClausewitz(Buffer.from(source), 'events/window.txt');
  for (const assignment of assignments(document.root)) {
    if (assignment.value.type !== 'block') continue;
    if (firstScalar(assignment.value, 'id')?.value !== eventId) continue;
    return eventWindowDefinition(assignment.value, eventId, assignment.key.value as EventType);
  }
  throw new Error(`event ${eventId} not found in test source`);
}

function codes(model: ReturnType<typeof buildEventWindowModel>): string[] {
  return model.diagnostics.map(({ code }) => code);
}

describe('event window choice', () => {
  it.each([
    ['country_event', 'EventWindow', true],
    ['state_event', 'EventWindow', true],
    ['news_event', 'EventWindow_News', true],
    ['unit_leader_event', 'EventWindow_leader', false],
    ['operative_leader_event', 'EventWindow_Operative', false],
  ] as const)('maps %s to %s', (type, windowName, hasPicture) => {
    expect(chooseEventWindow(type)).toEqual({
      windowName,
      hasPicture,
      optionTemplate: 'event_option_entry',
    });
  });
});

describe('event window scenario', () => {
  it('turns title, desc, picture and options into scenario values and rows', () => {
    const definition = definitionOf(
      `country_event = {
        id = t.1 title = t.1.t desc = t.1.d picture = GFX_t_pic
        option = { name = t.1.a }
        option = { name = t.1.b }
      }`,
      't.1',
    );
    const model = buildEventWindowModel(definition);
    expect(model.windowName).toBe('EventWindow');
    expect(model.scenario).toEqual({
      id: 't.1',
      values: {
        'Title.text': 't.1.t',
        'Description.text': 't.1.d',
        'event_picture.image': 'GFX_t_pic',
      },
      visibility: {},
      lists: {
        options_grid: [
          { id: '1', entryContainer: 'event_option_entry', 'Name.text': 't.1.a' },
          { id: '2', entryContainer: 'event_option_entry', 'Name.text': 't.1.b' },
        ],
      },
    });
    expect(model.pictureSprite).toBe('GFX_t_pic');
    expect(codes(model)).toEqual([]);
    expect(model.approximations.join(' ')).toContain('stretches the description');
  });

  it('picks the first unconditional desc and reports the choice', () => {
    const definition = definitionOf(
      `country_event = {
        id = t.2 title = t.2.t picture = GFX_t_pic
        desc = { text = t.2.d_cond trigger = { has_country_flag = x } }
        desc = { text = t.2.d_plain }
        desc = t.2.d_other
        option = { name = t.2.a }
      }`,
      't.2',
    );
    const model = buildEventWindowModel(definition);
    expect(model.scenario.values).toMatchObject({ 'Description.text': 't.2.d_plain' });
    expect(codes(model)).toContain('EVENT_WINDOW_TEXT_VARIANT_APPROXIMATED');
    expect(model.approximations.join(' ')).toContain('t.2.d_plain');
  });

  it('falls back to the first conditional desc when none is unconditional', () => {
    const definition = definitionOf(
      `country_event = {
        id = t.3 title = t.3.t picture = GFX_t_pic
        desc = { text = t.3.d1 trigger = { has_country_flag = a } }
        desc = { text = t.3.d2 trigger = { has_country_flag = b } }
        option = { name = t.3.a }
      }`,
      't.3',
    );
    const model = buildEventWindowModel(definition);
    expect(model.scenario.values).toMatchObject({ 'Description.text': 't.3.d1' });
    expect(model.approximations.join(' ')).toContain('trigger is not evaluated');
  });

  it('reports an option without a name and leaves its text empty', () => {
    const definition = definitionOf(
      'country_event = { id = t.4 title = t.4.t desc = t.4.d picture = GFX_t_pic option = { add_stability = 0.01 } }',
      't.4',
    );
    const model = buildEventWindowModel(definition);
    expect(model.scenario.lists).toEqual({
      options_grid: [{ id: '1', entryContainer: 'event_option_entry', 'Name.text': '' }],
    });
    const finding = model.diagnostics.find(
      ({ code }) => code === 'EVENT_WINDOW_OPTION_NAME_MISSING',
    );
    expect(finding?.severity).toBe('warning');
  });

  it('leaves the picture out and reports it as info when the event has none', () => {
    const definition = definitionOf(
      'country_event = { id = t.5 title = t.5.t desc = t.5.d option = { name = t.5.a } }',
      't.5',
    );
    const model = buildEventWindowModel(definition);
    expect(model.scenario.visibility).toEqual({ event_picture: false });
    expect(model.scenario.values).not.toHaveProperty('event_picture.image');
    const finding = model.diagnostics.find(({ code }) => code === 'EVENT_WINDOW_PICTURE_MISSING');
    expect(finding?.severity).toBe('info');
  });

  it('notes option triggers as not evaluated', () => {
    const definition = definitionOf(
      `country_event = { id = t.6 title = t.6.t desc = t.6.d picture = GFX_t_pic
        option = { name = t.6.a trigger = { has_country_flag = x } } }`,
      't.6',
    );
    expect(codes(buildEventWindowModel(definition))).toContain(
      'EVENT_WINDOW_OPTION_TRIGGERS_NOT_EVALUATED',
    );
  });

  it('does not draw a picture on a leader window and says so', () => {
    const definition = definitionOf(
      'unit_leader_event = { id = t.7 title = t.7.t desc = t.7.d picture = GFX_t_pic option = { name = t.7.a } }',
      't.7',
    );
    const model = buildEventWindowModel(definition);
    expect(model.windowName).toBe('EventWindow_leader');
    expect(model.scenario.values).not.toHaveProperty('event_picture.image');
    expect(model.approximations.join(' ')).toContain('has no event picture');
  });

  it('reads a hidden event as hidden', () => {
    expect(
      definitionOf('country_event = { id = t.8 hidden = yes option = { name = t.8.a } }', 't.8')
        .hidden,
    ).toBe(true);
    expect(definitionOf('country_event = { id = t.9 hide_window = yes }', 't.9').hidden).toBe(true);
  });

  it('builds a legal scenario id from an event id with odd characters', () => {
    const model = buildEventWindowModel(
      definitionOf('country_event = { id = ns.1-b title = a desc = b }', 'ns.1-b'),
    );
    expect(model.scenario.id).toMatch(/^[A-Za-z0-9][A-Za-z0-9._-]*$/u);
  });
});
