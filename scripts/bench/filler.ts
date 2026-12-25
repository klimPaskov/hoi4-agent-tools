import { appendFile, mkdir, writeFile } from 'node:fs/promises';
import path from 'node:path';

/**
 * Files that make a small synthetic mod as large as a real one: about one file in nine is script,
 * localisation or interface text of 15 to 40 KB, the rest are small pictures, which is how a mod
 * with 40,000 files looks. Every identifier is unique and every reference resolves, so the answers
 * about the fixtures below stay right and only the amount of work grows.
 */
interface Kind {
  share: number;
  file(index: number): string;
  text(index: number): string;
}

const lines = (count: number, line: (index: number) => string): string =>
  Array.from({ length: count }, (_, index) => line(index)).join('\n');

const KINDS: readonly Kind[] = [
  {
    share: 22,
    file: (n) => `events/filler_${n}.txt`,
    text: (n) =>
      `add_namespace = filler_${n}\n${lines(
        52,
        (i) => `country_event = {
	id = filler_${n}.${i + 1}
	title = filler_${n}.${i + 1}.t
	desc = filler_${n}.${i + 1}.d
	picture = GFX_filler_picture_${n % 200}
	is_triggered_only = yes
	trigger = { has_country_flag = filler_flag_${n}_${i} filler_trigger_${n % 100}_1 = yes }
	immediate = { set_country_flag = filler_seen_${n}_${i} }
	option = {
		name = filler_${n}.${i + 1}.a
		ai_chance = { base = 10 modifier = { factor = 2 has_war = yes } }
		filler_effect_${n % 100}_1 = yes
		country_event = { id = filler_${n}.${((i + 1) % 52) + 1} days = 5 random_days = 3 }
	}
	option = {
		name = filler_${n}.${i + 1}.b
		add_political_power = 25
		set_country_flag = filler_flag_${n}_${(i + 1) % 52}
	}
}`,
      )}\n`,
  },
  {
    share: 26,
    file: (n) => `localisation/english/filler_${n}_l_english.yml`,
    text: (n) =>
      `\uFEFFl_english:\n${lines(
        52,
        (i) =>
          ` filler_${n}.${i + 1}.t:0 "Filler title ${n} ${i}"\n filler_${n}.${i + 1}.d:0 "A long text about §Y[ROOT.GetName]§! in place ${n}, part ${i}. ${'It goes on for a while, as texts of events do. '.repeat(6)}"\n filler_${n}.${i + 1}.a:0 "The first answer"\n filler_${n}.${i + 1}.b:0 "The second answer"\n filler_idea_${n}_${i}:0 "Idea ${n} ${i}"\n filler_idea_${n}_${i}_desc:0 "What the idea does."\n filler_focus_${n}_${i}:0 "Focus ${n} ${i}"\n filler_focus_${n}_${i}_desc:0 "What the focus does."\n filler_decision_${n}_${i}:0 "Decision ${n} ${i}"`,
      )}\n`,
  },
  {
    share: 12,
    file: (n) => `common/scripted_effects/filler_${n}.txt`,
    text: (n) =>
      `${lines(
        120,
        (i) => `filler_effect_${n}_${i} = {
	if = {
		limit = { has_country_flag = filler_flag_${n}_${i % 52} }
		add_political_power = ${i}
		set_country_flag = filler_done_${n}_${i}
	}
	else = { add_stability = 0.01 add_ideas = filler_idea_${n % 100}_${i % 52} }
}`,
      )}\n`,
  },
  {
    share: 8,
    file: (n) => `common/scripted_triggers/filler_${n}.txt`,
    text: (n) =>
      `${lines(
        180,
        (i) =>
          `filler_trigger_${n}_${i} = {\n\tOR = {\n\t\thas_war = yes\n\t\thas_country_flag = filler_done_${n % 100}_${i % 120}\n\t}\n}`,
      )}\n`,
  },
  {
    share: 10,
    file: (n) => `common/ideas/filler_${n}.txt`,
    text: (n) =>
      `ideas = {\n\tcountry = {\n${lines(
        120,
        (i) =>
          `\t\tfiller_idea_${n}_${i} = {\n\t\t\tpicture = GFX_filler_picture_${i}\n\t\t\tallowed = { always = yes }\n\t\t\tmodifier = { stability_factor = 0.0${(i % 9) + 1} political_power_gain = 0.1 }\n\t\t}`,
      )}\n\t}\n}\n`,
  },
  {
    share: 8,
    file: (n) => `common/decisions/filler_${n}.txt`,
    text: (n) =>
      `filler_category_${n} = {\n${lines(
        60,
        (i) =>
          `\tfiller_decision_${n}_${i} = {\n\t\ticon = generic\n\t\tcost = ${i}\n\t\tdays_remove = 30\n\t\tavailable = { filler_trigger_${n % 100}_${i} = yes }\n\t\tcomplete_effect = { country_event = { id = filler_${n % 100}.${(i % 52) + 1} } }\n\t\tremove_effect = { filler_effect_${n % 100}_${i} = yes }\n\t\tai_will_do = { base = 1 modifier = { factor = 0 has_war = no } }\n\t}`,
      )}\n}\n`,
  },
  {
    share: 4,
    file: (n) => `common/national_focus/filler_${n}.txt`,
    text: (n) =>
      `focus_tree = {\n\tid = filler_tree_${n}\n\tcountry = { factor = 0 }\n${lines(
        120,
        (i) =>
          `\tfocus = {\n\t\tid = filler_focus_${n}_${i}\n\t\ticon = GFX_filler_picture_${i}\n\t\tx = ${(i % 10) * 2}\n\t\ty = ${Math.floor(i / 10)}\n\t\tcost = 10\n${i < 10 ? '' : `\t\tprerequisite = { focus = filler_focus_${n}_${i - 10} }\n`}\t\tcompletion_reward = { add_political_power = 50 }\n\t}`,
      )}\n}\n`,
  },
  {
    share: 6,
    file: (n) => `interface/filler_${n}.gfx`,
    text: (n) =>
      `spriteTypes = {\n${lines(
        240,
        (i) =>
          `\tspriteType = {\n\t\tname = "GFX_filler_picture_${n === 0 ? i : `${n}_${i}`}"\n\t\ttexturefile = "gfx/filler/${n % 100}/picture_${i}.dds"\n\t}`,
      )}\n}\n`,
  },
  {
    share: 4,
    file: (n) => `interface/filler_${n}.gui`,
    text: (n) =>
      `guiTypes = {\n\tcontainerWindowType = {\n\t\tname = "filler_window_${n}"\n\t\tposition = { x = 0 y = 0 }\n\t\tsize = { width = 800 height = 600 }\n${lines(
        120,
        (i) =>
          `\t\ticonType = {\n\t\t\tname = "filler_icon_${i}"\n\t\t\tposition = { x = ${i * 8} y = ${i * 4} }\n\t\t\tspriteType = "GFX_filler_picture_${i}"\n\t\t}`,
      )}\n\t}\n}\n`,
  },
];

/** 4 by 4 pixels, uncompressed, 32 bits: the smallest picture a texture reader accepts. */
function picture(): Buffer {
  const bytes = Buffer.alloc(128 + 64, 0x7f);
  bytes.fill(0, 0, 128);
  bytes.write('DDS ', 0, 'latin1');
  for (const [offset, value] of [
    [4, 124],
    [8, 0x100f],
    [12, 4],
    [16, 4],
    [20, 16],
    [76, 32],
    [80, 0x41],
    [88, 32],
    [92, 0x00ff0000],
    [96, 0x0000ff00],
    [100, 0x000000ff],
    [108, 0x1000],
  ] as const)
    bytes.writeUInt32LE(value, offset);
  bytes.writeUInt32LE(0xff000000, 104);
  return bytes;
}

async function inBatches(count: number, task: (index: number) => Promise<void>): Promise<void> {
  for (let start = 0; start < count; start += 200)
    await Promise.all(
      Array.from({ length: Math.min(200, count - start) }, (_, index) => task(start + index)),
    );
}

/** Adds `files` files to a mod. */
export async function addFiller(mod: string, files: number): Promise<void> {
  const text = Math.round(files / 9);
  const made = new Set<string>();
  const put = async (relative: string, content: string | Buffer): Promise<void> => {
    const file = path.join(mod, ...relative.split('/'));
    const folder = path.dirname(file);
    if (!made.has(folder)) {
      await mkdir(folder, { recursive: true });
      made.add(folder);
    }
    await writeFile(file, content);
  };
  let written = 0;
  for (const kind of KINDS) {
    const count = Math.max(1, Math.round((text * kind.share) / 100));
    await inBatches(count, (index) => put(kind.file(index), kind.text(index)));
    written += count;
    if (kind.file(0).startsWith('common/decisions/')) {
      await put(
        'common/decisions/categories/filler_categories.txt',
        `${lines(count, (n) => `filler_category_${n} = { icon = generic allowed = { always = yes } }`)}\n`,
      );
      written += 1;
    }
  }
  const dds = picture();
  await inBatches(Math.max(0, files - written), (index) =>
    put(`gfx/filler/${Math.floor(index / 120)}/picture_${index % 120}.dds`, dds),
  );
}

/** Changes one script file, as an agent does between two calls. */
export async function touchFiller(mod: string, round: number): Promise<void> {
  await appendFile(
    path.join(mod, 'common', 'scripted_effects', 'filler_0.txt'),
    `filler_effect_changed_${round} = { add_political_power = ${round} }\n`,
  );
}
