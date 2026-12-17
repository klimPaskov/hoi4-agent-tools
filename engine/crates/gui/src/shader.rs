//! Sprite and progress-bar shader recognition.
//!
//! Adapted from `src/hoi4_agent_tools/gui/shader.ts` (main b55a8aad). A bounded colour-expression
//! interpreter, never an HLSL executor: unsupported sampling, geometry, branches and nonlinear
//! colour operations come back as `supported: false` with the TypeScript's reason text.

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;

use crate::types::{GuiProgressShader, GuiSpriteShader, TextureFilter, TextureFiltering};

pub const GUI_SHADER_MAX_BYTES: usize = 262_144;
const MAX_TOKENS: usize = 4_096;
const MAX_TOKEN_LENGTH: usize = 256;
const MAX_DEPTH: usize = 64;
const MAX_STATEMENTS: usize = 128;
const MAX_COEFFICIENT: f64 = 1_000_000.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuiShaderEffect {
    Up,
    Over,
    Down,
    Disable,
}

impl GuiShaderEffect {
    pub fn as_str(self) -> &'static str {
        match self {
            GuiShaderEffect::Up => "Up",
            GuiShaderEffect::Over => "Over",
            GuiShaderEffect::Down => "Down",
            GuiShaderEffect::Disable => "Disable",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GuiShaderUniforms {
    pub time: f64,
    pub animation_time: f64,
    pub colour: Option<[f64; 4]>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum GuiShaderResult {
    Supported(GuiSpriteShader),
    Unsupported(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum GuiProgressShaderResult {
    Supported(GuiProgressShader),
    Unsupported(String),
}

pub struct Provenance<'a> {
    pub path: &'a str,
    pub sha256: &'a str,
}

type Channel = [f64; 5];
type Value = Vec<Channel>;
type Fail<T> = Result<T, String>;

fn constant(value: f64) -> Channel {
    [0.0, 0.0, 0.0, 0.0, value]
}

fn is_constant(value: &Channel) -> bool {
    value[..4].iter().all(|entry| *entry == 0.0)
}

fn identity() -> Value {
    vec![[1.0, 0.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0, 0.0]]
}

fn unsupported<T>(reason: &str) -> Fail<T> {
    // The TypeScript truncates at 512 UTF-16 units.
    let units: Vec<u16> = reason.encode_utf16().collect();
    if units.len() > 512 {
        Err(format!("{}...", String::from_utf16_lossy(&units[..509])))
    } else {
        Err(reason.to_string())
    }
}

fn checked(value: [f64; 5]) -> Fail<Channel> {
    if value.iter().any(|entry| !entry.is_finite() || entry.abs() > MAX_COEFFICIENT) {
        return unsupported("Shader colour arithmetic exceeds its finite coefficient budget.");
    }
    Ok(value)
}

fn map_channel(channel: &Channel, f: impl Fn(f64) -> f64) -> Fail<Channel> {
    checked([f(channel[0]), f(channel[1]), f(channel[2]), f(channel[3]), f(channel[4])])
}

fn binary(left: &Value, right: &Value, operator: &str) -> Fail<Value> {
    let width = left.len().max(right.len());
    if ![1, width].contains(&left.len()) || ![1, width].contains(&right.len()) {
        return unsupported("Shader vector widths do not agree.");
    }
    let mut out = Vec::with_capacity(width);
    for index in 0..width {
        let a = &left[if left.len() == 1 { 0 } else { index }];
        let b = &right[if right.len() == 1 { 0 } else { index }];
        let channel = match operator {
            "+" | "-" => {
                let sign = if operator == "+" { 1.0 } else { -1.0 };
                let mut result = [0.0; 5];
                for component in 0..5 {
                    result[component] = a[component] + sign * b[component];
                }
                checked(result)?
            }
            "*" => {
                if is_constant(a) {
                    map_channel(b, |entry| entry * a[4])?
                } else if is_constant(b) {
                    map_channel(a, |entry| entry * b[4])?
                } else {
                    return unsupported("Multiplication of two sampled colour expressions is nonlinear.");
                }
            }
            "/" if is_constant(b) && b[4] != 0.0 => map_channel(a, |entry| entry / b[4])?,
            _ => return unsupported("Shader division requires a finite nonzero constant divisor."),
        };
        out.push(channel);
    }
    Ok(out)
}

fn components(swizzle: &str, width: usize) -> Fail<Vec<usize>> {
    let alphabet = if !swizzle.is_empty() && swizzle.bytes().all(|b| b"rgba".contains(&b)) { "rgba" } else { "xyzw" };
    let result: Vec<Option<usize>> = swizzle.chars().map(|c| alphabet.find(c)).collect();
    if result.is_empty() || result.len() > 4 || result.iter().any(|index| index.is_none_or(|index| index >= width)) {
        return unsupported("Shader swizzle is outside its vector.");
    }
    Ok(result.into_iter().flatten().collect())
}

macro_rules! re {
    ($pattern:expr) => {{
        static CELL: LazyLock<Regex> = LazyLock::new(|| Regex::new($pattern).expect("shader pattern"));
        &*CELL
    }};
}

fn without_comments(source: &str) -> Fail<String> {
    let stripped = re!(r"(?s)/\*.*?\*/").replace_all(source, " ").into_owned();
    let stripped = re!(r"//[^\r\n]*").replace_all(&stripped, "").into_owned();
    if stripped.contains("/*") {
        return unsupported("Shader has an unterminated comment.");
    }
    Ok(stripped)
}

fn inactive_features(source: &str) -> Fail<String> {
    struct Branch {
        parent: bool,
        condition: bool,
        alternative: bool,
    }
    let directive = re!(r"^\s*[#@]([A-Za-z0-9_]+)(?:\s+(.*?))?\s*$");
    let mut stack: Vec<Branch> = Vec::new();
    let mut active = true;
    let mut output: Vec<&str> = Vec::new();
    // `split(/\r?\n/)`: a trailing `\r` before `\n` goes with the separator.
    for line in source.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line)) {
        let Some(captures) = directive.captures(line) else {
            if active {
                output.push(line);
            }
            continue;
        };
        let command = captures.get(1).map(|m| m.as_str()).unwrap_or("");
        let argument = captures.get(2).map(|m| m.as_str());
        if command == "ifdef" || command == "ifndef" {
            if !["ANIMATED", "MASKING"].contains(&argument.unwrap_or("")) {
                return unsupported(&format!(
                    "Shader feature {} has no supported binding.",
                    argument.unwrap_or("(missing)")
                ));
            }
            if stack.len() >= MAX_DEPTH {
                return unsupported("Shader preprocessor nesting exceeds its budget.");
            }
            let condition = command == "ifndef";
            stack.push(Branch { parent: active, condition, alternative: false });
            active = active && condition;
        } else if command == "else" && argument.is_none() {
            match stack.last_mut() {
                Some(branch) if !branch.alternative => {
                    branch.alternative = true;
                    active = branch.parent && !branch.condition;
                }
                _ => return unsupported("Shader has an unmatched else."),
            }
        } else if command == "endif" && argument.is_none() {
            match stack.pop() {
                Some(branch) => active = branch.parent,
                None => return unsupported("Shader has an unmatched endif."),
            }
        } else {
            return unsupported(&format!("Shader directive {command} is not supported."));
        }
    }
    if !stack.is_empty() {
        return unsupported("Shader has an unterminated conditional feature.");
    }
    Ok(output.join("\n"))
}

/// The sticky token pattern of the TypeScript, one match at an offset.
fn next_token(source: &str, offset: usize) -> Option<&str> {
    static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^(?:\s+|(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+)(?:[eE][+-]?[0-9]+)?[fF]?|[A-Za-z_][A-Za-z0-9_]*|[+*/-]=|[{}()\[\],;.=+*/-])",
        )
        .expect("token pattern")
    });
    TOKEN.find(&source[offset..]).map(|m| m.as_str())
}

fn tokenize(source: &str) -> Fail<Vec<String>> {
    let mut tokens: Vec<String> = Vec::new();
    let mut offset = 0;
    while offset < source.len() {
        let Some(token) = next_token(source, offset) else {
            return unsupported("Shader contains unsupported expression syntax.");
        };
        offset += token.len();
        if token.trim().is_empty() {
            continue;
        }
        if token.encode_utf16().count() > MAX_TOKEN_LENGTH {
            return unsupported("Shader token length exceeds its budget.");
        }
        tokens.push(token.to_string());
        if tokens.len() > MAX_TOKENS {
            return unsupported("Shader token count exceeds its budget.");
        }
    }
    Ok(tokens)
}

fn is_identifier(token: &str) -> bool {
    let mut chars = token.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// `/^float([1-4])?$/`: the vector width of a declaration or constructor name.
fn float_width(name: &str) -> Option<usize> {
    let rest = name.strip_prefix("float")?;
    match rest {
        "" => Some(1),
        "1" | "2" | "3" | "4" => rest.parse().ok(),
        _ => None,
    }
}

struct ColourInterpreter<'a> {
    tokens: &'a [String],
    input_name: &'a str,
    offset: usize,
    depth: usize,
    variables: HashMap<String, Value>,
}

impl<'a> ColourInterpreter<'a> {
    fn new(tokens: &'a [String], input_name: &'a str, uniforms: &GuiShaderUniforms) -> Self {
        let mut variables = HashMap::new();
        variables.insert(
            "Color".to_string(),
            uniforms.colour.unwrap_or([1.0; 4]).iter().map(|value| constant(*value)).collect(),
        );
        variables.insert("Time".to_string(), vec![constant(uniforms.time)]);
        variables.insert("AnimationTime".to_string(), vec![constant(uniforms.animation_time)]);
        ColourInterpreter { tokens, input_name, offset: 0, depth: 0, variables }
    }

    fn peek(&self) -> Option<&str> {
        self.tokens.get(self.offset).map(String::as_str)
    }

    fn take(&mut self) -> Fail<String> {
        let token = self.tokens.get(self.offset).cloned();
        self.offset += 1;
        token.map_or_else(|| unsupported("Shader expression ended unexpectedly."), Ok)
    }

    fn require(&mut self, token: &str) -> Fail<()> {
        if self.take()? != token {
            return unsupported(&format!("Shader expected {token}."));
        }
        Ok(())
    }

    fn identifier(&mut self) -> Fail<String> {
        let token = self.take()?;
        if is_identifier(&token) { Ok(token) } else { unsupported("Shader expected an identifier.") }
    }

    fn function_call(&mut self, name: &str) -> Fail<Value> {
        self.require("(")?;
        if name == "tex2D" {
            self.require("MapTexture")?;
            self.require(",")?;
            let input = self.input_name.to_string();
            self.require(&input)?;
            self.require(".")?;
            self.require("vTexCoord")?;
            self.require(")")?;
            return Ok(identity());
        }
        let mut args: Vec<Value> = Vec::new();
        if self.peek() != Some(")") {
            loop {
                args.push(self.expression(0)?);
                if args.len() > 4 {
                    return unsupported("Shader call exceeds its argument budget.");
                }
                if self.peek() != Some(",") {
                    break;
                }
                self.take()?;
            }
        }
        self.require(")")?;
        if let Some(width) = float_width(name) {
            let channels: Vec<Channel> = args.iter().flatten().copied().collect();
            if channels.len() == 1 {
                return Ok(vec![channels[0]; width]);
            }
            if channels.len() != width {
                return unsupported("Shader vector constructor has the wrong width.");
            }
            return Ok(channels);
        }
        if name == "dot" && args.len() == 2 && args[0].len() == args[1].len() {
            let product = binary(&args[0], &args[1], "*")?;
            let mut sum: Channel = constant(0.0);
            for channel in product {
                sum = binary(&vec![sum], &vec![channel], "+")?[0];
            }
            return Ok(vec![sum]);
        }
        if name == "lerp" && args.len() == 3 {
            let difference = binary(&args[1], &args[0], "-")?;
            let scaled = binary(&difference, &args[2], "*")?;
            return binary(&args[0], &scaled, "+");
        }
        if ["saturate", "abs"].contains(&name) && args.len() == 1 {
            let mut out = Vec::new();
            for channel in &args[0] {
                if !is_constant(channel) {
                    return unsupported(&format!("{name} of sampled colour is nonlinear."));
                }
                out.push(constant(if name == "abs" { channel[4].abs() } else { channel[4].clamp(0.0, 1.0) }));
            }
            return Ok(out);
        }
        if ["min", "max", "pow"].contains(&name)
            && args.len() == 2
            && args.iter().all(|arg| arg.len() == 1 && is_constant(&arg[0]))
        {
            let a = args[0][0][4];
            let b = args[1][0][4];
            let value = match name {
                "min" => a.min(b),
                "max" => a.max(b),
                _ => js_pow(a, b),
            };
            return Ok(vec![checked([0.0, 0.0, 0.0, 0.0, value])?]);
        }
        unsupported(&format!("Shader call {name} is not a supported affine colour operation."))
    }

    fn primary(&mut self) -> Fail<Value> {
        let token = self.take()?;
        let mut value: Value;
        if token == "(" {
            value = self.expression(0)?;
            self.require(")")?;
        } else if token == "-" || token == "+" {
            let operand = self.expression(3)?;
            value = binary(&vec![constant(if token == "-" { -1.0 } else { 1.0 })], &operand, "*")?;
        } else if token.starts_with(|c: char| c.is_ascii_digit() || c == '.') {
            let text = token.strip_suffix(['f', 'F']).unwrap_or(&token);
            let number = text.parse::<f64>().unwrap_or(f64::NAN);
            value = vec![checked([0.0, 0.0, 0.0, 0.0, number])?];
        } else if self.peek() == Some("(") {
            value = self.function_call(&token)?;
        } else {
            value = match self.variables.get(&token) {
                Some(value) => value.clone(),
                None => return unsupported(&format!("Shader value {token} is unresolved.")),
            };
        }
        while self.peek() == Some(".") {
            self.take()?;
            let swizzle = self.identifier()?;
            let indexes = components(&swizzle, value.len())?;
            value = indexes.into_iter().map(|index| value[index]).collect();
        }
        Ok(value)
    }

    fn expression(&mut self, minimum_precedence: i32) -> Fail<Value> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            self.depth -= 1;
            return unsupported("Shader expression nesting exceeds its budget.");
        }
        let result = self.expression_body(minimum_precedence);
        self.depth -= 1;
        result
    }

    fn expression_body(&mut self, minimum_precedence: i32) -> Fail<Value> {
        let mut value = self.primary()?;
        loop {
            let operator = self.peek().map(str::to_string);
            let precedence = match operator.as_deref() {
                Some("+") | Some("-") => 1,
                Some("*") | Some("/") => 2,
                _ => -1,
            };
            if precedence < minimum_precedence {
                return Ok(value);
            }
            self.take()?;
            let right = self.expression(precedence + 1)?;
            value = binary(&value, &right, operator.as_deref().unwrap_or(""))?;
        }
    }

    fn run(&mut self) -> Fail<Vec<f64>> {
        for _ in 0..MAX_STATEMENTS {
            let first = self.identifier()?;
            if first == "return" {
                let value = self.expression(0)?;
                self.require(";")?;
                if value.len() != 4 || self.offset != self.tokens.len() {
                    return unsupported("Shader must finish with one four-channel colour return.");
                }
                return Ok(value.iter().flatten().copied().collect());
            }
            let declaration = float_width(&first);
            let name = if declaration.is_none() { first.clone() } else { self.identifier()? };
            if ["Color", "Time", "AnimationTime"].contains(&name.as_str()) {
                return unsupported("Shader cannot assign to a uniform.");
            }
            if declaration.is_some() && self.variables.contains_key(&name) {
                return unsupported("Shader redeclares a value.");
            }
            let existing = self.variables.get(&name).cloned();
            let mut swizzle: Option<Vec<usize>> = None;
            if self.peek() == Some(".") {
                self.take()?;
                let text = self.identifier()?;
                let indexes = components(&text, existing.as_ref().map_or(0, Vec::len))?;
                let mut seen = indexes.clone();
                seen.sort_unstable();
                seen.dedup();
                if seen.len() != indexes.len() {
                    return unsupported("Shader assignment repeats a swizzle component.");
                }
                swizzle = Some(indexes);
            }
            let operator = self.take()?;
            if !["=", "+=", "-=", "*=", "/="].contains(&operator.as_str()) {
                return unsupported("Shader statement is not an assignment.");
            }
            let width = match declaration {
                None => swizzle.as_ref().map(Vec::len).or(existing.as_ref().map(Vec::len)),
                Some(width) => Some(width),
            };
            let Some(width) = width else {
                return unsupported(&format!("Shader assignment to {name} is undeclared."));
            };
            let mut value = self.expression(0)?;
            self.require(";")?;
            if value.len() == 1 {
                value = vec![value[0]; width];
            }
            if value.len() != width {
                return unsupported("Shader assignment changes vector width.");
            }
            if operator != "=" {
                let Some(existing) = existing.as_ref().filter(|_| declaration.is_none()) else {
                    return unsupported("Shader compound assignment has no prior value.");
                };
                let left: Value = match &swizzle {
                    None => existing.clone(),
                    Some(indexes) => indexes.iter().map(|index| existing[*index]).collect(),
                };
                value = binary(&left, &value, &operator[..1])?;
            }
            match swizzle {
                None => {
                    self.variables.insert(name, value);
                }
                Some(indexes) => {
                    let mut replaced = existing.unwrap_or_default();
                    for (component, index) in indexes.into_iter().enumerate() {
                        replaced[index] = value[component];
                    }
                    self.variables.insert(name, replaced);
                }
            }
        }
        unsupported("Shader statement count exceeds its budget.")
    }
}

/// `Math.pow`: the result for the cases `f64::powf` and JavaScript disagree on.
fn js_pow(base: f64, exponent: f64) -> f64 {
    if exponent.is_nan() || (base.abs() == 1.0 && exponent.is_infinite()) {
        return f64::NAN;
    }
    base.powf(exponent)
}

fn main_codes(source: &str) -> Fail<HashMap<String, String>> {
    let mut codes = HashMap::new();
    for captures in re!(r"(?s)\bMainCode\s+([A-Za-z0-9_]+)\s*\[\[(.*?)\]\]").captures_iter(source) {
        let name = captures[1].to_string();
        if codes.contains_key(&name) {
            return unsupported("Shader has duplicate named programs.");
        }
        codes.insert(name, captures[2].to_string());
    }
    Ok(codes)
}

fn strip_whitespace(source: &str) -> String {
    re!(r"\s+").replace_all(source, "").into_owned()
}

fn assert_native_vertex(source: &str) -> Fail<()> {
    let program = strip_whitespace(&inactive_features(source)?);
    let Some(captures) = re!(r"(?s)^VS_OUTPUTmain\((?:const)?VS_INPUT([A-Za-z0-9_]+)\)\{VS_OUTPUT([A-Za-z0-9_]+);(.*)\}$")
        .captures(&program)
    else {
        return unsupported("Shader vertex program is not the supported native sprite transform.");
    };
    let (input, output, body) = (&captures[1], &captures[2], &captures[3]);
    let prefix = format!(
        "{output}.vPosition=mul(WorldViewProjectionMatrix,float4({input}.vPosition.xyz,1));{output}.vTexCoord={input}.vTexCoord;"
    );
    let endings = [String::new(), format!("{output}.vTexCoord+=Offset;"), format!("{output}.vTexCoord.x+=vXOffset;")];
    if !endings.iter().any(|offset| body == format!("{prefix}{offset}return{output};")) {
        return unsupported("Shader changes sprite geometry or texture coordinates beyond native atlas offsets.");
    }
    Ok(())
}

fn fields(source: &str) -> Fail<HashMap<String, String>> {
    let mut result: HashMap<String, String> = HashMap::new();
    let pattern = re!(
        r#"\b([A-Za-z0-9_]+)\s*=\s*(?:"([^"\r\n]*)"|([A-Za-z_][A-Za-z0-9_]*|[+-]?(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+)))"#
    );
    let mut remainder = String::new();
    let mut last = 0;
    for captures in pattern.captures_iter(source) {
        let whole = captures.get(0).expect("match");
        remainder.push_str(&source[last..whole.start()]);
        last = whole.end();
        let name = captures[1].to_string();
        if result.contains_key(&name) {
            return unsupported("Shader render state has a duplicate field.");
        }
        let value = captures.get(2).or_else(|| captures.get(3)).map(|m| m.as_str()).unwrap_or("");
        result.insert(name, value.to_string());
    }
    remainder.push_str(&source[last..]);
    if !remainder.trim().is_empty() {
        return unsupported("Shader render state contains unsupported syntax.");
    }
    Ok(result)
}

fn filter_mode(sampler: &HashMap<String, String>, key: &str, label: &str) -> Fail<TextureFilter> {
    match sampler.get(key).map(String::as_str) {
        Some("Linear") => Ok(TextureFilter::Linear),
        Some("Point") => Ok(TextureFilter::Nearest),
        _ => unsupported(&format!("{label}{key} is not a supported texture filter.")),
    }
}

fn texture_filtering(source: &str) -> Fail<TextureFiltering> {
    let samplers: Vec<_> = re!(r"\bMapTexture\s*=\s*\{([^{}]*)\}").captures_iter(source).collect();
    if samplers.len() != 1 {
        return unsupported("Shader must bind one primary MapTexture sampler.");
    }
    let sampler = fields(&samplers[0][1])?;
    if sampler.get("Index").map(String::as_str) != Some("0")
        || sampler.get("AddressU").map(String::as_str) != Some("Clamp")
        || sampler.get("AddressV").map(String::as_str) != Some("Clamp")
        || sampler.get("MipFilter").map(String::as_str) != Some("None")
    {
        return unsupported("Shader sampler requires primary texture slot zero, clamp addressing and no mip filtering.");
    }
    let allowed = ["Index", "MagFilter", "MinFilter", "MipFilter", "AddressU", "AddressV", "MipMapLodBias"];
    if sampler.keys().any(|key| !allowed.contains(&key.as_str())) {
        return unsupported("Shader sampler has unsupported fields.");
    }
    Ok(TextureFiltering {
        magnification: filter_mode(&sampler, "MagFilter", "Shader ")?,
        minification: filter_mode(&sampler, "MinFilter", "Shader ")?,
    })
}

fn assert_straight_alpha_blend(source: &str) -> Fail<()> {
    let blends: Vec<_> = re!(r"\bBlendState\s+[A-Za-z0-9_]+\s*\{([^{}]*)\}").captures_iter(source).collect();
    let blend_fields = if blends.len() == 1 { fields(&blends[0][1])? } else { HashMap::new() };
    let lower = |key: &str| blend_fields.get(key).map(|value| value.to_lowercase());
    let allowed = ["BlendEnable", "SourceBlend", "DestBlend", "AlphaTest", "BlendOp"];
    if blends.len() != 1
        || blend_fields.get("BlendEnable").map(String::as_str) != Some("yes")
        || lower("SourceBlend").as_deref() != Some("src_alpha")
        || lower("DestBlend").as_deref() != Some("inv_src_alpha")
        || (blend_fields.contains_key("AlphaTest") && blend_fields.get("AlphaTest").map(String::as_str) != Some("no"))
        || (blend_fields.contains_key("BlendOp") && lower("BlendOp").as_deref() != Some("add"))
        || blend_fields.keys().any(|key| !allowed.contains(&key.as_str()))
    {
        return unsupported("Shader does not use supported straight-alpha sprite blending.");
    }
    Ok(())
}

/// The `Effect <name> { ... }` blocks of `effect` (a `matchAll` plus the name filter).
fn named_effects<'a>(clean: &'a str, effect: &str) -> Vec<&'a str> {
    re!(r"\bEffect\s+([A-Za-z0-9_]+)\s*\{([^{}]*)\}")
        .captures_iter(clean)
        .filter(|captures| &captures[1] == effect)
        .map(|captures| captures.get(2).map_or("", |m| m.as_str()))
        .collect()
}

/// Recognize the native two-source threshold operation, never execute arbitrary shader code.
pub fn compile_gui_progress_effect(source: &str, provenance: &Provenance<'_>, effect: &str) -> GuiProgressShaderResult {
    match compile_progress(source, provenance, effect) {
        Ok(shader) => GuiProgressShaderResult::Supported(shader),
        Err(reason) => GuiProgressShaderResult::Unsupported(reason),
    }
}

fn compile_progress(source: &str, provenance: &Provenance<'_>, effect: &str) -> Fail<GuiProgressShader> {
    if source.len() > GUI_SHADER_MAX_BYTES {
        return unsupported("Shader source exceeds its byte budget.");
    }
    let clean = without_comments(source)?;
    if re!(r"(?m)^\s*[#@]").is_match(&clean) || re!(r"\bIncludes\s*=\s*\{\s*[^\s}]").is_match(&clean) {
        return unsupported("Progress shader has unbound includes or feature directives.");
    }
    let effects = named_effects(&clean, effect);
    if effects.len() != 1 {
        return unsupported(&format!("Shader must define exactly one {effect} effect."));
    }
    let effect_fields = fields(effects[0])?;
    let (Some(pixel), Some(vertex)) = (effect_fields.get("PixelShader"), effect_fields.get("VertexShader")) else {
        return unsupported("Progress shader effect has unsupported render-state overrides.");
    };
    if effect_fields.len() != 2 {
        return unsupported("Progress shader effect has unsupported render-state overrides.");
    }
    let programs = main_codes(&clean)?;
    let vertex_source = programs.get(vertex).map(|text| strip_whitespace(text));
    let vertex_program = vertex_source.as_deref().and_then(|text| {
        re!(r"(?s)^VS_OUTPUTmain\((?:const)?VS_INPUT([A-Za-z0-9_]+)\)\{VS_OUTPUT([A-Za-z0-9_]+);(.*)\}$").captures(text)
    });
    let Some(vertex_program) = vertex_program else {
        return unsupported("Progress vertex program is not a native transform.");
    };
    let (input, output, body) = (&vertex_program[1], &vertex_program[2], &vertex_program[3]);
    if body
        != format!(
            "{output}.vPosition=mul(WorldViewProjectionMatrix,{input}.vPosition);{output}.vTexCoord0={input}.vTexCoord;{output}.vTexCoord0.y=-{output}.vTexCoord0.y;return{output};"
        )
    {
        return unsupported("Progress shader changes native geometry or texture coordinates.");
    }
    let pixel_source = programs.get(pixel);
    let program = pixel_source.and_then(|text| {
        re!(r"(?s)^\s*float4\s+main\(\s*(?:const\s+)?VS_OUTPUT\s+([A-Za-z0-9_]+)\s*\)\s*:\s*PDX_COLOR\s*\{(.*)\}\s*$")
            .captures(text)
    });
    let Some(program) = program else {
        return unsupported("Progress shader pixel program is missing or unsupported.");
    };
    let variable = &program[1];
    let (first, second) = if effect == "Color" {
        ("vFirstColor".to_string(), "vSecondColor".to_string())
    } else {
        (format!("tex2D(TextureOne,{variable}.vTexCoord0.xy)"), format!("tex2D(TextureTwo,{variable}.vTexCoord0.xy)"))
    };
    let pixel_body = strip_whitespace(&program[2]);
    if pixel_body != format!("if({variable}.vTexCoord0.x<=CurrentState)return{first};elsereturn{second};") {
        return unsupported("Progress pixel program is not a supported two-source threshold operation.");
    }
    assert_straight_alpha_blend(&clean)?;
    let mut filtering: Option<TextureFiltering> = None;
    if effect == "Texture" {
        let mut modes: Vec<TextureFiltering> = Vec::new();
        for (index, name) in ["TextureOne", "TextureTwo"].into_iter().enumerate() {
            let pattern = Regex::new(&format!(r"\b{name}\s*=\s*\{{([^{{}}]*)\}}")).expect("sampler pattern");
            let declarations: Vec<_> = pattern.captures_iter(&clean).collect();
            if declarations.len() != 1 {
                return unsupported(&format!("Progress shader must bind one {name} sampler."));
            }
            let sampler = fields(&declarations[0][1])?;
            let allowed = ["Index", "MagFilter", "MinFilter", "MipFilter", "AddressU", "AddressV"];
            if sampler.get("Index").map(String::as_str) != Some(index.to_string().as_str())
                || sampler.get("MipFilter").map(String::as_str) != Some("None")
                || sampler.get("AddressU").map(String::as_str) != Some("Wrap")
                || sampler.get("AddressV").map(String::as_str) != Some("Wrap")
                || sampler.keys().any(|key| !allowed.contains(&key.as_str()))
            {
                return unsupported("Progress samplers require their declared slots, wrap addressing and no mip filtering.");
            }
            let mode = |key: &str| -> Fail<TextureFilter> {
                match sampler.get(key).map(String::as_str) {
                    Some("Point") => Ok(TextureFilter::Nearest),
                    Some("Linear") => Ok(TextureFilter::Linear),
                    _ => unsupported(&format!("Unsupported progress {key}.")),
                }
            };
            modes.push(TextureFiltering { magnification: mode("MagFilter")?, minification: mode("MinFilter")? });
        }
        if modes[0] != modes[1] {
            return unsupported("Progress textures require matching filtering modes.");
        }
        filtering = Some(modes[0]);
    }
    Ok(GuiProgressShader {
        source_path: provenance.path.to_string(),
        source_hash: provenance.sha256.to_string(),
        effect: effect.to_string(),
        entry_point: pixel.clone(),
        composition: "threshold".to_string(),
        texture_filtering: filtering,
    })
}

pub fn compile_gui_shader_effect(
    source: &str,
    provenance: &Provenance<'_>,
    effect: GuiShaderEffect,
    uniforms: &GuiShaderUniforms,
) -> GuiShaderResult {
    match compile_sprite(source, provenance, effect, uniforms) {
        Ok(shader) => GuiShaderResult::Supported(shader),
        Err(reason) => GuiShaderResult::Unsupported(reason),
    }
}

fn compile_sprite(
    source: &str,
    provenance: &Provenance<'_>,
    effect: GuiShaderEffect,
    uniforms: &GuiShaderUniforms,
) -> Fail<GuiSpriteShader> {
    if source.len() > GUI_SHADER_MAX_BYTES {
        return unsupported("Shader source exceeds its byte budget.");
    }
    if [uniforms.time, uniforms.animation_time]
        .into_iter()
        .chain(uniforms.colour.into_iter().flatten())
        .any(|value| !value.is_finite() || value.abs() > MAX_COEFFICIENT)
    {
        return unsupported("Shader uniforms must be finite and within their coefficient budget.");
    }
    let clean = without_comments(source)?;
    if re!(r"(?m)^\s*[#@](?:define|undef|include|if|elif|pragma)\b").is_match(&clean) {
        return unsupported("Shader contains unbound preprocessor definitions or expressions.");
    }
    let name = effect.as_str();
    let effects = named_effects(&clean, name);
    if effects.len() != 1 {
        return unsupported(&format!("Shader must define exactly one {name} effect."));
    }
    let effect_fields = fields(effects[0])?;
    let (Some(pixel), Some(vertex)) = (effect_fields.get("PixelShader"), effect_fields.get("VertexShader")) else {
        return unsupported("Shader effect has unsupported render-state overrides.");
    };
    if effect_fields.len() != 2 {
        return unsupported("Shader effect has unsupported render-state overrides.");
    }
    let programs = main_codes(&clean)?;
    let (Some(pixel_source), Some(vertex_source)) = (programs.get(pixel), programs.get(vertex)) else {
        return unsupported("Shader effect entry point is missing.");
    };
    assert_native_vertex(vertex_source)?;
    assert_straight_alpha_blend(&clean)?;
    let active = inactive_features(pixel_source)?;
    let Some(program) = re!(
        r"(?s)^\s*float4\s+main\(\s*(?:const\s+)?VS_OUTPUT\s+([A-Za-z0-9_]+)\s*\)\s*:\s*PDX_COLOR\s*\{([^{}]*)\}\s*$"
    )
    .captures(&active) else {
        return unsupported("Shader pixel program has unsupported control flow.");
    };
    let tokens = tokenize(&program[2])?;
    let colour_matrix = ColourInterpreter::new(&tokens, &program[1], uniforms).run()?;
    let filtering = texture_filtering(&clean)?;
    Ok(GuiSpriteShader {
        source_path: provenance.path.to_string(),
        source_hash: provenance.sha256.to_string(),
        effect: name.to_string(),
        entry_point: pixel.clone(),
        texture_filtering: filtering,
        colour_matrix,
    })
}
