import { spawn } from 'node:child_process';
import { statSync } from 'node:fs';
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';

const root = path.resolve(import.meta.dirname, '..');
const temporary = await mkdtemp(path.join(tmpdir(), 'hoi4-agent-inspector-'));
/**
 * The tools on the shared Rust engine (hoi4.source_lookup, hoi4.mod_index) answer only with a
 * hoi4-engine binary; the spawned server uses HOI4_ENGINE, else this checkout's cargo build.
 */
const engineFile = process.platform === 'win32' ? 'hoi4-engine.exe' : 'hoi4-engine';
const builtEngine = ['release', 'debug']
  .map((profile) => path.join(root, 'engine', 'target', profile, engineFile))
  .find((candidate) => {
    try {
      return statSync(candidate).isFile();
    } catch {
      return false;
    }
  });
const engineEnvironment =
  (process.env.HOI4_ENGINE ?? '') === '' && builtEngine !== undefined
    ? { HOI4_ENGINE: builtEngine }
    : {};
const modRoot = path.join(temporary, 'mods');
const mod = path.join(modRoot, 'fixture');
const storage = path.join(temporary, 'storage');
const config = path.join(temporary, 'config.json');
const publicToolNames = [
  'hoi4.focus_inspect',
  'hoi4.focus_render',
  'hoi4.focus_rewrite',
  'hoi4.gui_inspect',
  'hoi4.gui_render',
  'hoi4.gui_rewrite',
  'hoi4.map_inspect',
  'hoi4.map_rewrite',
  'hoi4.localisation_write',
  'hoi4.idea_write',
  'hoi4.oob_write',
  'hoi4.character_write',
  'hoi4.country_write',
  'hoi4.event_write',
  'hoi4.decision_write',
  'hoi4.tech_write',
  'hoi4.doctrine_write',
  'hoi4.common_write',
  'hoi4.reference_search',
  'hoi4.reference_read',
  'hoi4.reference_context',
  'hoi4.source_lookup',
  'hoi4.script_validate',
  'hoi4.error_log',
  'hoi4.explain_error',
  'hoi4.mod_health',
  'hoi4.script_guard',
  'hoi4.mod_index',
  'hoi4.localisation_inspect',
  'hoi4.idea_inspect',
  'hoi4.system_inspect',
  'hoi4.unit_inspect',
  'hoi4.asset_inspect',
  'hoi4.skill',
  'hoi4.compat_check',
  'hoi4.event_inspect',
  'hoi4.event_render',
  'hoi4.impact_inspect',
  'hoi4.decision_inspect',
  'hoi4.mechanic_test',
  'hoi4.package_check',
  'hoi4.scenario_test',
  'hoi4.tech_inspect',
  'hoi4.tech_render',
  'hoi4.probability_inspect',
  'hoi4.probability_analyze',
  'hoi4.job_inspect',
  'hoi4.job_cancel',
] as const;
const artifactResourceTemplate =
  'hoi4-agent://workspace/{workspaceId}/artifact/{sha256}/{provenanceHash}/{name}';
const skillResourceTemplate = 'hoi4-agent://workspace/{workspaceId}/skill/{name}';

interface InspectorPackageManifest {
  bin?: string | Record<string, string>;
}

const inspectorPackagePath = fileURLToPath(
  import.meta.resolve('@modelcontextprotocol/inspector/package.json'),
);
const inspectorPackage = JSON.parse(
  await readFile(inspectorPackagePath, 'utf8'),
) as InspectorPackageManifest;
const inspectorBin =
  typeof inspectorPackage.bin === 'string'
    ? inspectorPackage.bin
    : inspectorPackage.bin?.['mcp-inspector'];
if (inspectorBin === undefined || path.isAbsolute(inspectorBin))
  throw new Error('The official MCP Inspector package does not declare a relative executable.');
const inspectorExecutable = path.resolve(path.dirname(inspectorPackagePath), inspectorBin);

interface InspectorRun {
  code: number;
  stderr: string;
  stdout: string;
}

function exactNames(actual: readonly string[], expected: readonly string[]): boolean {
  return JSON.stringify([...actual].sort()) === JSON.stringify([...expected].sort());
}

async function runInspector(
  method: string,
  methodArguments: readonly string[] = [],
): Promise<InspectorRun> {
  const executable = process.execPath;
  const args = [
    inspectorExecutable,
    '--cli',
    'node',
    path.join(root, 'dist', 'bin', 'stdio.js'),
    '-e',
    `HOI4_AGENT_CONFIG=${config}`,
    '-e',
    'HOI4_AGENT_TOOLS_PROFILES=all',
    // The inspector gives the server only the variables named with -e.
    ...Object.entries(engineEnvironment).flatMap(([name, value]) => ['-e', `${name}=${value}`]),
    '--connect-timeout',
    '60000',
    '--format',
    'json',
    '--method',
    method,
    ...methodArguments,
  ];
  return new Promise((resolve, reject) => {
    const child = spawn(executable, args, {
      cwd: root,
      env: {
        ...process.env,
        ...engineEnvironment,
        HOI4_AGENT_CONFIG: config,
        HOI4_AGENT_TOOLS_PROFILES: 'all',
      },
      stdio: ['ignore', 'pipe', 'pipe'],
      windowsHide: true,
    });
    let stdout = '';
    let stderr = '';
    child.stdout.on('data', (chunk: Buffer) => (stdout += chunk.toString('utf8')));
    child.stderr.on('data', (chunk: Buffer) => (stderr += chunk.toString('utf8')));
    child.once('error', reject);
    child.once('exit', (code) => resolve({ code: code ?? 1, stderr, stdout }));
  });
}

function successfulJson(run: InspectorRun, label: string): unknown {
  if (run.code !== 0)
    throw new Error(`${label} failed\nstdout:\n${run.stdout}\nstderr:\n${run.stderr}`);
  try {
    const parsed = JSON.parse(run.stdout.trim()) as unknown;
    if (
      parsed !== null &&
      typeof parsed === 'object' &&
      !Array.isArray(parsed) &&
      'result' in parsed
    )
      return parsed.result;
    return parsed;
  } catch {
    throw new Error(`${label} returned non-JSON stdout\n${run.stdout}`);
  }
}

function successfulToolResult(run: InspectorRun, label: string): Record<string, unknown> {
  const result = successfulJson(run, label) as {
    isError?: unknown;
    structuredContent?: Record<string, unknown>;
  };
  if (result.isError === true || result.structuredContent?.status !== 'ok') {
    throw new Error(`${label} returned an unsuccessful tool result\n${run.stdout}`);
  }
  return result.structuredContent;
}

try {
  await Promise.all([
    mkdir(path.join(mod, 'common', 'national_focus'), { recursive: true }),
    mkdir(path.join(mod, 'common', 'on_actions'), { recursive: true }),
    mkdir(path.join(mod, 'common', 'technologies'), { recursive: true }),
    mkdir(path.join(mod, 'common', 'technology_tags'), { recursive: true }),
    mkdir(path.join(mod, 'events'), { recursive: true }),
    mkdir(path.join(mod, 'interface'), { recursive: true }),
    mkdir(path.join(mod, 'localisation', 'english'), { recursive: true }),
    mkdir(path.join(mod, 'paradox_wiki'), { recursive: true }),
    mkdir(path.join(mod, 'script_docs'), { recursive: true }),
    mkdir(storage),
  ]);
  await Promise.all([
    writeFile(
      path.join(mod, 'script_docs', 'effect_docs.log'),
      'add_power\n  Supported Scopes: COUNTRY\n  Fixture command for native scope qualification.\n',
    ),
    writeFile(
      path.join(mod, 'paradox_wiki', 'Event modding - Hearts of Iron 4 Wiki.md'),
      '# Event modding\n## Events\nUse country_event for an event.\n',
    ),
    writeFile(
      path.join(mod, 'common', 'national_focus', 'inspector.txt'),
      'focus_tree = { id = inspector focus = { id = inspector_root x = 0 y = 0 cost = 10 ai_will_do = { factor = 2 modifier = { factor = 3 has_war = yes } } } }\n',
    ),
    writeFile(
      path.join(mod, 'common', 'on_actions', 'inspector.txt'),
      'on_actions = { on_startup = { effect = { country_event = inspector.1 } } }\n',
    ),
    writeFile(
      path.join(mod, 'events', 'inspector.txt'),
      'add_namespace = inspector\ncountry_event = { id = inspector.1 title = inspector.1.t is_triggered_only = yes option = { name = inspector.1.a } }\n',
    ),
    writeFile(
      path.join(mod, 'common', 'technologies', 'inspector.txt'),
      'technologies = { inspector_tech_1 = { start_year = 1936 folder = { name = inspector_folder position = { x = 0 y = 0 } } path = { leads_to_tech = inspector_tech_2 } categories = { inspector_category } } inspector_tech_2 = { start_year = 1938 folder = { name = inspector_folder position = { x = 0 y = 1 } } categories = { inspector_category } } }\n',
    ),
    writeFile(
      path.join(mod, 'common', 'technology_tags', 'inspector.txt'),
      'technology_categories = { inspector_category }\ntechnology_folders = { inspector_folder = { ledger = army } }\n',
    ),
    writeFile(
      path.join(mod, 'interface', 'inspector_technology.gui'),
      'containerWindowType = { name = inspector_folder gridBoxType = { name = inspector_tech_1_tree position = { x = 0 y = 0 } slotsize = { width = 110 height = 96 } format = UP } }\n',
    ),
    writeFile(
      path.join(mod, 'localisation', 'english', 'inspector_l_english.yml'),
      '\ufeffl_english:\ninspector.1.t: "Inspector Event"\ninspector.1.a: "Finish"\ninspector_tech_1: "Inspector Technology I"\ninspector_tech_1_desc: "First inspector technology."\ninspector_tech_2: "Inspector Technology II"\ninspector_tech_2_desc: "Second inspector technology."\ninspector_folder: "Inspector Folder"\n',
    ),
  ]);
  await writeFile(
    config,
    `${JSON.stringify({
      version: 1,
      serverStateRoot: path.join(temporary, 'state'),
      storageRoots: [storage],
      workspaces: [
        {
          id: 'inspector',
          name: 'Official Inspector fixture',
          root: mod,
          artifactRoot: path.join(storage, 'artifacts'),
          cacheRoot: path.join(storage, 'cache'),
        },
      ],
    })}\n`,
  );

  const tools = successfulJson(await runInspector('tools/list'), 'Inspector tools/list') as {
    tools?: Array<{ name?: string }>;
  };
  const toolNames = tools.tools?.flatMap(({ name }) => (name === undefined ? [] : [name])) ?? [];
  if (!exactNames(toolNames, publicToolNames)) {
    throw new Error(`Inspector returned the wrong public tools: ${toolNames.join(', ')}`);
  }

  const commandCheck = successfulToolResult(
    await runInspector('tools/call', [
      '--tool-name',
      'hoi4.script_validate',
      '--tool-arg',
      'workspaceId=inspector',
      '--tool-arg',
      'source=add_power = 2',
      '--tool-arg',
      'kind=effect',
      '--tool-arg',
      'scope=country',
      '--tool-arg',
      'documentation=script_doc',
    ]),
    'Inspector hoi4.script_validate',
  );
  const commandData = commandCheck.data as { valid?: boolean; checkedCommands?: number };
  if (commandData.valid !== true || commandData.checkedCommands !== 1)
    throw new Error('Inspector command check missed its documented fixture command');

  const referenceSearch = successfulToolResult(
    await runInspector('tools/call', [
      '--tool-name',
      'hoi4.reference_search',
      '--tool-arg',
      'workspaceId=inspector',
      '--tool-arg',
      'query=country_event',
    ]),
    'Inspector hoi4.reference_search',
  );
  const referenceData = referenceSearch.data as {
    results?: Array<{ id?: string; revision?: string }>;
  };
  const citation = referenceData.results?.[0];
  if (citation?.id === undefined || citation.revision === undefined)
    throw new Error('Inspector reference search returned no citation');
  const referenceRead = successfulToolResult(
    await runInspector('tools/call', [
      '--tool-name',
      'hoi4.reference_read',
      '--tool-arg',
      'workspaceId=inspector',
      '--tool-arg',
      `id=${citation.id}`,
      '--tool-arg',
      `revision=${citation.revision}`,
    ]),
    'Inspector hoi4.reference_read',
  );
  if (!(referenceRead.data as { text?: string }).text?.includes('country_event'))
    throw new Error('Inspector reference read lost the cited section');
  successfulToolResult(
    await runInspector('tools/call', [
      '--tool-name',
      'hoi4.reference_context',
      '--tool-arg',
      'workspaceId=inspector',
      '--tool-arg',
      'surface=event',
    ]),
    'Inspector hoi4.reference_context',
  );
  const sourceLookup = successfulToolResult(
    await runInspector('tools/call', [
      '--tool-name',
      'hoi4.source_lookup',
      '--tool-arg',
      'workspaceId=inspector',
      '--tool-arg',
      'symbol=inspector.1',
      '--tool-arg',
      'kind=event',
    ]),
    'Inspector hoi4.source_lookup',
  );
  if ((sourceLookup.data as { definitionCount?: number }).definitionCount !== 1)
    throw new Error('Inspector source lookup missed its exact event');

  const templates = successfulJson(
    await runInspector('resources/templates/list'),
    'Inspector resources/templates/list',
  ) as { resourceTemplates?: Array<{ uriTemplate?: string }> };
  const templateUris =
    templates.resourceTemplates?.flatMap(({ uriTemplate }) =>
      uriTemplate === undefined ? [] : [uriTemplate],
    ) ?? [];
  if (!exactNames(templateUris, [artifactResourceTemplate, skillResourceTemplate])) {
    throw new Error(`Inspector returned the wrong resource templates: ${templateUris.join(', ')}`);
  }

  const resources = successfulJson(
    await runInspector('resources/list'),
    'Inspector resources/list',
  ) as { resources?: Array<{ uri?: string }> };
  // A local stdio server lists only its process status; workspace content stays non-enumerable.
  const resourceUris = resources.resources?.map(({ uri }) => uri ?? '') ?? [];
  if (!exactNames(resourceUris, ['hoi4-agent://server/status'])) {
    throw new Error(`Inspector returned unexpected fixed resources: ${resourceUris.join(', ')}`);
  }

  const prompts = successfulJson(await runInspector('prompts/list'), 'Inspector prompts/list') as {
    prompts?: Array<{ name?: string }>;
  };
  const promptNames =
    prompts.prompts?.flatMap(({ name }) => (name === undefined ? [] : [name])) ?? [];
  if (!exactNames(promptNames, ['hoi4.probability_analysis'])) {
    throw new Error(`Inspector returned the wrong prompts: ${promptNames.join(', ')}`);
  }

  const inspected = successfulToolResult(
    await runInspector('tools/call', [
      '--tool-name',
      'hoi4.event_inspect',
      '--tool-arg',
      'workspaceId=inspector',
      '--tool-arg',
      'mode=scan',
    ]),
    'Inspector hoi4.event_inspect',
  );
  if (inspected.code !== 'EVENT_INSPECTED') {
    throw new Error(`Inspector event inspection returned ${String(inspected.code)}`);
  }
  const inspectedArtifacts = inspected.artifacts as
    Array<{ uri?: unknown; mimeType?: unknown }> | undefined;
  const inspectedJsonUri = inspectedArtifacts?.find(
    ({ uri, mimeType }) => typeof uri === 'string' && mimeType === 'application/json',
  )?.uri;
  if (typeof inspectedJsonUri !== 'string') {
    throw new Error('Inspector event inspection did not link its JSON artifact');
  }
  const inspectedResource = successfulJson(
    await runInspector('resources/read', ['--uri', inspectedJsonUri]),
    'Inspector resources/read event artifact',
  ) as { contents?: Array<{ mimeType?: unknown; text?: unknown }> };
  const inspectedResourceContent = inspectedResource.contents?.[0];
  if (
    inspectedResourceContent?.mimeType !== 'application/json' ||
    typeof inspectedResourceContent.text !== 'string'
  ) {
    throw new Error('Inspector event artifact resource was not returned as JSON text');
  }
  const inspectedArtifact = JSON.parse(inspectedResourceContent.text) as {
    schemaVersion?: unknown;
    workspaceId?: unknown;
    mode?: unknown;
  };
  if (
    inspectedArtifact.schemaVersion !== 'event-analysis.v1' ||
    inspectedArtifact.workspaceId !== 'inspector' ||
    inspectedArtifact.mode !== 'scan'
  ) {
    throw new Error('Inspector event artifact resource contained unexpected evidence');
  }

  const rendered = successfulToolResult(
    await runInspector('tools/call', [
      '--tool-name',
      'hoi4.event_render',
      '--tool-arg',
      'workspaceId=inspector',
      '--tool-arg',
      'view=overview',
      'includeHtml=false',
    ]),
    'Inspector hoi4.event_render',
  );
  if (rendered.code !== 'EVENT_RENDERED') {
    throw new Error(`Inspector event render returned ${String(rendered.code)}`);
  }

  const proposedSource =
    'add_namespace = inspector\ncountry_event = { id = inspector.1 title = inspector.1.t is_triggered_only = yes option = { name = inspector.1.a country_event = inspector.2 } }\ncountry_event = { id = inspector.2 title = inspector.2.t is_triggered_only = yes option = { name = inspector.2.a } }\n';
  const compared = successfulToolResult(
    await runInspector('tools/call', [
      '--tool-name',
      'hoi4.event_inspect',
      '--tool-arg',
      'workspaceId=inspector',
      '--tool-arg',
      'mode=compare',
      '--tool-arg',
      `proposedSources=${JSON.stringify([{ relativePath: 'events/inspector.txt', source: proposedSource }])}`,
      'render=false',
    ]),
    'Inspector hoi4.event_inspect compare',
  );
  if (compared.code !== 'EVENT_COMPARED') {
    throw new Error(`Inspector event comparison returned ${String(compared.code)}`);
  }

  const technologyInspected = successfulToolResult(
    await runInspector('tools/call', [
      '--tool-name',
      'hoi4.tech_inspect',
      '--tool-arg',
      'workspaceId=inspector',
      '--tool-arg',
      'mode=explain',
      '--tool-arg',
      'technologyId=inspector_tech_2',
    ]),
    'Inspector hoi4.tech_inspect',
  );
  if (technologyInspected.code !== 'TECH_INSPECTED') {
    throw new Error(`Inspector technology inspection returned ${String(technologyInspected.code)}`);
  }

  const technologyRendered = successfulToolResult(
    await runInspector('tools/call', [
      '--tool-name',
      'hoi4.tech_render',
      '--tool-arg',
      'workspaceId=inspector',
      '--tool-arg',
      'view=folder',
      '--tool-arg',
      'folderId=inspector_folder',
      '--tool-arg',
      'includeHtml=false',
    ]),
    'Inspector hoi4.tech_render',
  );
  if (technologyRendered.code !== 'TECH_RENDERED') {
    throw new Error(`Inspector technology render returned ${String(technologyRendered.code)}`);
  }

  const proposedTechnologySource =
    'technologies = { inspector_tech_1 = { start_year = 1936 folder = { name = inspector_folder position = { x = 0 y = 0 } } path = { leads_to_tech = inspector_tech_3 } categories = { inspector_category } } inspector_tech_3 = { start_year = 1940 folder = { name = inspector_folder position = { x = 0 y = 1 } } categories = { inspector_category } } }\n';
  const technologyCompared = successfulToolResult(
    await runInspector('tools/call', [
      '--tool-name',
      'hoi4.tech_inspect',
      '--tool-arg',
      'workspaceId=inspector',
      '--tool-arg',
      'mode=compare',
      '--tool-arg',
      `proposedSources=${JSON.stringify([{ relativePath: 'common/technologies/inspector.txt', source: proposedTechnologySource }])}`,
      '--tool-arg',
      'render=false',
    ]),
    'Inspector hoi4.tech_inspect compare',
  );
  if (technologyCompared.code !== 'TECH_COMPARED') {
    throw new Error(`Inspector technology comparison returned ${String(technologyCompared.code)}`);
  }

  const probabilityInspected = successfulToolResult(
    await runInspector('tools/call', [
      '--tool-name',
      'hoi4.probability_inspect',
      '--tool-arg',
      'workspaceId=inspector',
      '--tool-arg',
      'adapter=national_focus_ai_will_do',
      '--tool-arg',
      'source={"identifier":"inspector_root"}',
      '--tool-arg',
      'candidatePool=["inspector_root"]',
      '--tool-arg',
      'evaluate=false',
    ]),
    'Inspector hoi4.probability_inspect',
  );
  if (probabilityInspected.code !== 'PROBABILITY_SOURCE_INSPECTED') {
    throw new Error(
      `Inspector probability inspection returned ${String(probabilityInspected.code)}`,
    );
  }

  process.stderr.write(
    `Official MCP Inspector verified ${publicToolNames.length} tools, one prompt, artifact resources, and reference, source, event, technology, probability, and job workflows.\n`,
  );
} finally {
  await rm(temporary, { recursive: true, force: true });
}
