//! The focus view on synthetic assets, so CI needs no game. The geometry asserted here is what
//! the in-game screenshots of game 1.19.4.1 showed at the default UI scale (hoi4-factory run27):
//! a focus item every 96 by 130 pixels, the plaque at item + (5, 40), the icon centred on
//! item + (87, 20), connector tiles in the column at item + 78 from item + 64 down to the bar at
//! item + 96, the exclusive mark at the left item + (167, 52), the title centred in the box at
//! item + (15, 58) sized 147 by 20. The exclusive line of a wider pair follows the GUI's
//! `national_focus_exclusive_item` container, not a capture.

use std::fs;
use std::path::{Path, PathBuf};

use hoi4_preview::focus::{FocusNode, FocusRenderRequest, FocusState, render};
use hoi4_preview::{Assets, LayerRoot};
use hoi4_texture::Image;

const PLAQUE_CAN_START: [u8; 4] = [10, 200, 10, 255];
const PLAQUE_UNAVAILABLE: [u8; 4] = [120, 20, 20, 255];
const ICON: [u8; 4] = [200, 200, 0, 255];
const SOLID: [u8; 4] = [1, 2, 250, 255];
const DOTTED: [u8; 4] = [3, 250, 4, 255];
const MARK: [u8; 4] = [250, 0, 250, 255];
const ARROW_LEFT: [u8; 4] = [0, 180, 90, 255];
const ARROW_RIGHT: [u8; 4] = [90, 180, 0, 255];
const LINE: [u8; 4] = [96, 121, 149, 255];
const LINE_OTHER_FRAME: [u8; 4] = [11, 12, 13, 255];
const LINE_RED: [u8; 4] = [125, 66, 66, 255];
const GLYPH: [u8; 4] = [255, 255, 255, 255];
const BACKGROUND: [u8; 4] = [30, 30, 30, 255];

fn solid(width: u32, height: u32, colour: [u8; 4]) -> Image {
    let mut image = Image::new(width, height);
    for pixel in image.rgba.chunks_exact_mut(4) {
        pixel.copy_from_slice(&colour);
    }
    image
}

fn set(image: &mut Image, x: u32, y: u32, colour: [u8; 4]) {
    let index = ((y * image.width + x) * 4) as usize;
    image.rgba[index..index + 4].copy_from_slice(&colour);
}

/// A link sheet: four 16 by 16 frames; frame 3 is solid, frame 4 dotted, the line two pixels wide
/// at column 7 and 8 or row 7 and 8, as the game's tiles draw it.
fn link_sheet(up: bool, down: bool, left: bool, right: bool) -> Image {
    let mut image = Image::new(64, 16);
    for (frame, colour) in [(2u32, SOLID), (3, DOTTED)] {
        for i in 0..16u32 {
            let on = |i: u32| frame == 2 || i % 4 < 2;
            if up && i <= 8 && on(i) || down && i >= 7 && on(i) {
                set(&mut image, frame * 16 + 7, i, colour);
                set(&mut image, frame * 16 + 8, i, colour);
            }
            if left && i <= 8 && on(i) || right && i >= 7 && on(i) {
                set(&mut image, frame * 16 + i, 7, colour);
                set(&mut image, frame * 16 + i, 8, colour);
            }
        }
    }
    image
}

/// An exclusive line sheet: frame 1 in `colour`, the other frames in another colour.
fn line_sheet(colour: [u8; 4]) -> Image {
    let mut image = Image::new(64, 16);
    for frame in 0..4u32 {
        let paint = if frame == 0 || colour == LINE_RED { colour } else { LINE_OTHER_FRAME };
        for x in 0..16 {
            set(&mut image, frame * 16 + x, 7, paint);
            set(&mut image, frame * 16 + x, 8, paint);
        }
    }
    image
}

fn write_png(root: &Path, relative: &str, image: &Image) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, hoi4_texture::pngio::encode(image, true)).unwrap();
}

/// A game folder with the sprites, textures and font the focus view uses.
fn synthetic_game(root: &Path) {
    let links = [
        ("up_down", true, true, false, false),
        ("left_right", false, false, true, true),
        ("down_left", false, true, true, false),
        ("down_right", false, true, false, true),
        ("up_left", true, false, true, false),
        ("up_right", true, false, false, true),
        ("down_left_right", false, true, true, true),
        ("up_left_right", true, false, true, true),
        ("up_down_left", true, true, true, false),
        ("up_down_right", true, true, false, true),
        ("up_down_left_right", true, true, true, true),
    ];
    let mut gfx = String::from("spriteTypes = {\n");
    for (name, up, down, left, right) in links {
        write_png(root, &format!("gfx/interface/focusview/focus_link_{name}.png"), &link_sheet(up, down, left, right));
        gfx.push_str(&format!(
            "spriteType = {{ name = \"GFX_focus_link_{name}\" textureFile = \"gfx/interface/focusview/focus_link_{name}.png\" noOfFrames = 4 }}\n"
        ));
    }
    // The mark sheet: frame 1 the mark, frame 2 the left arrow at its frame's left edge, frame 3
    // the right arrow at its right edge, as the game's sheet draws them.
    let mut mark = Image::new(96, 32);
    for y in 8..24 {
        for x in 8..24 {
            set(&mut mark, x, y, MARK);
        }
    }
    for y in 12..20 {
        for x in 0..4 {
            set(&mut mark, 32 + x, y, ARROW_LEFT);
            set(&mut mark, 64 + 28 + x, y, ARROW_RIGHT);
        }
    }
    write_png(root, "gfx/interface/focusview/focus_link_exclusive.png", &mark);
    // The exclusive lines: four 16 by 16 frames, the line two pixels high at rows 7 and 8.
    write_png(root, "gfx/interface/focusview/focus_exclusive_line1.png", &line_sheet(LINE));
    write_png(root, "gfx/interface/focusview/focus_exclusive_line2.png", &line_sheet(LINE_RED));
    write_png(root, "gfx/interface/plaque_can_start.png", &solid(164, 50, PLAQUE_CAN_START));
    write_png(root, "gfx/interface/plaque_unavailable.png", &solid(164, 50, PLAQUE_UNAVAILABLE));
    write_png(root, "gfx/interface/goals/goal_test.png", &solid(94, 76, ICON));
    write_png(root, "gfx/interface/tiles/tiled_bg.png", &solid(192, 192, BACKGROUND));
    gfx.push_str(
        "spriteType = { name = \"GFX_focus_link_exclusive\" textureFile = \"gfx/interface/focusview/focus_link_exclusive.png\" noOfFrames = 3 }
        corneredTileSpriteType = { name = \"GFX_focus_exclusive_line1\" textureFile = \"gfx/interface/focusview/focus_exclusive_line1.png\" noOfFrames = 4 }
        corneredTileSpriteType = { name = \"GFX_focus_exclusive_line2\" textureFile = \"gfx/interface/focusview/focus_exclusive_line2.png\" noOfFrames = 4 }
        spriteType = { name = \"GFX_focus_can_start\" textureFile = \"gfx/interface/plaque_can_start.png\" }
        spriteType = { name = \"GFX_focus_unavailable\" textureFile = \"gfx/interface/plaque_unavailable.png\" }
        spriteType = { name = \"GFX_goal_test\" textureFile = \"gfx//interface//goals//GOAL_TEST.png\" }
        corneredTileSpriteType = { name = \"GFX_tiled_bg\" size = { x = 192 y = 192 } textureFile = \"gfx/interface/tiles/tiled_bg.png\" borderSize = { x = 64 y = 64 } tilingCenter = yes }
        corneredTileSpriteType = { name = \"GFX_tiled_focus_bg\" textureFile = \"gfx/interface/tiles/tiled_bg.png\" borderSize = { x = 16 y = 16 } tilingCenter = no }
        }
        bitmapfonts = {
            bitmapfont = { name = \"hoi_16mbs\" fontfiles = { \"gfx/fonts/test_font\" } color = 0xffffffff }
        }\n",
    );
    fs::create_dir_all(root.join("interface")).unwrap();
    fs::write(root.join("interface/test.gfx"), gfx).unwrap();
    // One 6 by 10 glyph for every letter and digit used, advancing 8 pixels.
    write_png(root, "gfx/fonts/test_font.png", &solid(8, 12, GLYPH));
    let mut fnt = String::from("info face=\"Test\" size=16\ncommon lineHeight=16 base=13 scaleW=8 scaleH=12 pages=1\npage id=0 file=\"test_font.png\"\n");
    for c in "ABCDEFMOX0123456789(),".chars() {
        fnt.push_str(&format!("char id={} x=0 y=0 width=6 height=10 xoffset=1 yoffset=3 xadvance=8 page=0 chnl=15\n", c as u32));
    }
    fnt.push_str("char id=32 x=0 y=0 width=0 height=0 xoffset=0 yoffset=0 xadvance=4 page=0 chnl=15\n");
    fs::write(root.join("gfx/fonts/test_font.fnt"), fnt).unwrap();
}

fn node(id: &str, x: i32, y: i32, prerequisites: &[&[&str]], exclusive: &[&str]) -> FocusNode {
    FocusNode {
        id: id.into(),
        x,
        y,
        icon: Some("GFX_goal_test".into()),
        title: id.to_ascii_uppercase(),
        state: FocusState::Auto,
        prerequisites: prerequisites.iter().map(|g| g.iter().map(|s| s.to_string()).collect()).collect(),
        mutually_exclusive: exclusive.iter().map(|s| s.to_string()).collect(),
    }
}

fn temporary(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("hoi4-preview-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    root
}

fn pixel(image: &Image, x: i32, y: i32) -> [u8; 4] {
    let index = ((y as u32 * image.width + x as u32) * 4) as usize;
    image.rgba[index..index + 4].try_into().unwrap()
}

/// The run27 tree: two roots, a single prerequisite two columns and three rows away, an OR group
/// shared by two children, and an exclusive pair two columns apart.
fn run27() -> FocusRenderRequest {
    FocusRenderRequest {
        focuses: vec![
            node("m1", 0, 0, &[], &[]),
            node("m2", 3, 3, &[&["m1"]], &[]),
            node("b1", 6, 0, &[], &[]),
            node("b2", 8, 0, &[], &[]),
            node("b3", 6, 2, &[&["b1", "b2"]], &[]),
            node("b4", 8, 2, &[&["b1", "b2"]], &[]),
            node("e1", 10, 1, &[], &["e2"]),
            node("e2", 12, 1, &[], &["e1"]),
            node("x", 14, 0, &[], &[]),
        ],
        scale: 1.0,
        max_pixels: None,
        language: "l_english".into(),
    }
}

#[test]
fn draws_the_focus_view_where_the_game_does() {
    let root = temporary("view");
    synthetic_game(&root);
    let mut request = run27();
    request.focuses.last_mut().unwrap().icon = Some("GFX_missing_icon".into());
    let assets = Assets::new(vec![LayerRoot { name: "game".into(), path: root.clone(), replace_paths: Vec::new() }]);
    let rendered = render(&assets, &request).unwrap();
    let image = &rendered.image;
    // Item (0, 0) sits at the margin (13) plus the grid position (50, 50).
    let item = |x: i32, y: i32| (63 + x * 96, 63 + y * 130);

    // Plaques by state, icons centred above them.
    let (mx, my) = item(0, 0);
    assert_eq!(pixel(image, mx + 5, my + 40), PLAQUE_CAN_START);
    assert_eq!(pixel(image, mx + 5 + 163, my + 40 + 49), PLAQUE_CAN_START);
    let (m2x, m2y) = item(3, 3);
    assert_eq!(pixel(image, m2x + 5, m2y + 89), PLAQUE_UNAVAILABLE);
    assert_eq!(pixel(image, m2x + 87 - 47, m2y + 20 - 38), ICON);
    assert_eq!(pixel(image, m2x + 87 + 46, m2y + 20 + 37), ICON);
    assert_eq!(pixel(image, m2x + 87 - 48, m2y + 20 - 38), BACKGROUND);

    // Solid connector: down from m1, along the bar, down into m2.
    let column = mx + 78 + 7;
    assert_eq!(pixel(image, column, my + 96 - 4), SOLID, "drop under the parent");
    assert_eq!(pixel(image, column + 100, my + 96 + 7), SOLID, "the bar");
    assert_eq!(pixel(image, m2x + 78 + 7, my + 96 + 60), SOLID, "drop in the child's column");
    assert_eq!(pixel(image, m2x + 78 + 7, m2y - 30), SOLID, "into the child's icon");
    assert_eq!(pixel(image, column, my + 96 + 20), BACKGROUND, "no drop below the bar in the parent's column");

    // The OR group shares one dotted bar from b1's column to b2's.
    let (b1x, b1y) = item(6, 0);
    let (b2x, _) = item(8, 0);
    let bar = b1y + 96 + 7;
    let dotted: usize = (b1x + 78..b2x + 78).filter(|&x| pixel(image, x, bar) == DOTTED).count();
    assert!(dotted > 40, "dotted bar pixels: {dotted}");
    assert!((b1x + 78..b2x + 78).all(|x| pixel(image, x, bar) != SOLID));

    // The exclusive mark at the left item + (167, 52), centred in the 32-pixel gap.
    let (ex, ey) = item(10, 1);
    assert_eq!(pixel(image, ex + 167 + 8, ey + 52 + 8), MARK);
    assert_eq!(pixel(image, ex + 167 + 23, ey + 52 + 23), MARK);
    assert_eq!(rendered.report.drawn.exclusive_marks, 1);
    // Two columns apart the container is only the mark's width: no line, the arrows under the mark
    // (their outer pixels lie under the plaques).
    assert_eq!(pixel(image, ex + 167 + 3, ey + 52 + 12), ARROW_LEFT);
    assert_eq!(pixel(image, ex + 167 + 28, ey + 52 + 12), ARROW_RIGHT);
    assert_eq!(rendered.report.drawn.exclusive_lines, 0);
    assert_eq!(rendered.report.drawn.exclusive_pairs_without_line, 1);
    assert_eq!(rendered.report.drawn.exclusive_pairs_without_mark, 0);

    // Titles: glyphs inside the name box, centred.
    let text_row = my + 58 + (20 - 16) / 2 + 3 + 4;
    let lit: Vec<i32> = (mx + 15..mx + 162).filter(|&x| pixel(image, x, text_row) == GLYPH).collect();
    assert!(!lit.is_empty(), "title drawn");
    let centre = (lit.first().unwrap() + lit.last().unwrap()) / 2;
    assert!((centre - (mx + 15 + 73)).abs() <= 2, "title centred: {centre}");

    // The missing icon is reported against its focus, not drawn as something else.
    let missing = &rendered.report.missing;
    assert_eq!(missing.len(), 1, "{missing:?}");
    assert_eq!((missing[0].kind.as_str(), missing[0].name.as_str()), ("sprite", "GFX_missing_icon"));
    assert_eq!(missing[0].focus_ids, ["x"]);
    assert_eq!(rendered.report.drawn.icons, 8);
    assert_eq!(rendered.report.focuses.len(), 9);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_mod_overrides_the_view_and_its_assets() {
    let root = temporary("mod");
    let game = root.join("game");
    let modded = root.join("mod");
    synthetic_game(&game);
    // The mod spaces focuses wider and replaces the can-start plaque.
    fs::create_dir_all(modded.join("interface")).unwrap();
    fs::write(modded.join("interface/nationalfocusview.gui"), "guiTypes = { positionType = { name = \"focus_spacing\" position = { x = 120 y = 150 } } }")
        .unwrap();
    write_png(&modded, "gfx/interface/plaque_can_start.png", &solid(164, 50, [9, 9, 9, 255]));
    let layers = vec![
        LayerRoot { name: "game".into(), path: game, replace_paths: Vec::new() },
        LayerRoot { name: "mod".into(), path: modded, replace_paths: Vec::new() },
    ];
    let request = FocusRenderRequest {
        focuses: vec![node("a", 0, 0, &[], &[]), node("b", 1, 1, &[&["a"]], &[])],
        scale: 1.0,
        max_pixels: None,
        language: "l_english".into(),
    };
    let assets = Assets::new(layers);
    let rendered = render(&assets, &request).unwrap();
    assert_eq!(pixel(&rendered.image, 63 + 5, 63 + 40), [9, 9, 9, 255]);
    assert_eq!(rendered.report.focuses[1].x, 63 + 120 + 5);
    fs::remove_dir_all(root).unwrap();
}

/// Game 1.20.3 defines its fonts as `truetypefont` entries that name a `fontfiles` set of
/// `gfx/fonts/*.font`; there is no `.fnt` file. A layer in that form replaces the bitmap font.
#[test]
fn draws_titles_with_a_truetype_font() {
    let root = temporary("truetype");
    let game = root.join("game");
    let modded = root.join("mod");
    synthetic_game(&game);
    fs::create_dir_all(modded.join("interface")).unwrap();
    fs::create_dir_all(modded.join("gfx/fonts/test")).unwrap();
    fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/fonts/fixture_sans.ttf"), modded.join("gfx/fonts/test/TestSans.ttf")).unwrap();
    fs::write(
        modded.join("gfx/fonts/test_fonts.font"),
        "fontfiles = {\n\tname = \"test_sans\"\n\tgroup = {\n\t\tlanguages = { \"l_english\" }\n\t\tfiles = { \"gfx/fonts/test/TestSans.ttf\" }\n\t}\n}\n",
    )
    .unwrap();
    // The same name as the game's bitmap font, so the view's title font is now TrueType.
    fs::write(
        modded.join("interface/core.gfx"),
        "bitmapfonts = {\n\ttruetypefont = {\n\t\tname = \"hoi_16mbs\"\n\t\tfontfiles = \"test_sans\"\n\t\tsize = 20\n\t\tline_height = 16\n\t\tbaseline = 12\n\t\tcolor = 0xffffffff\n\t}\n}\n",
    )
    .unwrap();
    let layers = vec![
        LayerRoot { name: "game".into(), path: game, replace_paths: Vec::new() },
        LayerRoot { name: "mod".into(), path: modded, replace_paths: Vec::new() },
    ];
    let request = FocusRenderRequest {
        focuses: vec![FocusNode { title: "III".into(), ..node("abc", 0, 0, &[], &[]) }],
        scale: 1.0,
        max_pixels: None,
        language: "l_english".into(),
    };
    let rendered = render(&Assets::new(layers), &request).unwrap();
    assert!(rendered.report.missing.is_empty(), "{:?}", rendered.report.missing);
    // Three posts ("I" of the fixture font: 2 pixels wide at size 20, advancing 5.2 pixels), centred in the name box at item + (15, 58), 147 wide.
    let (mx, my) = (63, 63);
    let row = my + 58 + (20 - 16) / 2 + 12 - 3;
    let lit: Vec<i32> = (mx + 15..mx + 162).filter(|&x| pixel(&rendered.image, x, row) == GLYPH).collect();
    assert!(!lit.is_empty(), "title drawn");
    let runs = lit.windows(2).filter(|w| w[1] != w[0] + 1).count() + 1;
    assert_eq!(runs, 3, "one run of lit pixels per letter: {lit:?}");
    let centre = (lit.first().unwrap() + lit.last().unwrap()) / 2;
    assert!((centre - (mx + 15 + 73)).abs() <= 2, "title centred: {centre}");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_truetype_font_without_its_set_is_reported() {
    let root = temporary("truetype-missing");
    synthetic_game(&root);
    fs::write(root.join("interface/zz_fonts.gfx"), "bitmapfonts = { truetypefont = { name = \"hoi_16mbs\" fontfiles = \"nowhere\" size = 12 } }").unwrap();
    let request = FocusRenderRequest { focuses: vec![node("a", 0, 0, &[], &[])], scale: 1.0, max_pixels: None, language: "l_english".into() };
    let rendered = render(&Assets::new(vec![LayerRoot { name: "game".into(), path: root.clone(), replace_paths: Vec::new() }]), &request).unwrap();
    let font = rendered.report.missing.iter().find(|m| m.kind == "font").expect("font reported");
    assert!(font.message.contains("nowhere"), "{}", font.message);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_cached_workspace_sees_edits() {
    let root = temporary("cache");
    synthetic_game(&root);
    let preview = hoi4_preview::Preview::new();
    let layers = vec![LayerRoot { name: "game".into(), path: root.clone(), replace_paths: Vec::new() }];
    let request = FocusRenderRequest { focuses: vec![node("a", 0, 0, &[], &[])], scale: 1.0, max_pixels: None, language: "l_english".into() };
    let (_, report, _, timings) = preview.focus_png(layers.clone(), &request).unwrap();
    assert!(!timings.warm);
    assert!(report.missing.is_empty());
    // A new sprite file and a changed texture are both picked up by the next render.
    fs::write(
        root.join("interface/extra.gfx"),
        "spriteTypes = { spriteType = { name = \"GFX_goal_new\" textureFile = \"gfx/interface/goals/goal_test.png\" } }",
    )
    .unwrap();
    write_png(&root, "gfx/interface/plaque_can_start.png", &solid(164, 50, [7, 7, 7, 255]));
    let mut request = request;
    request.focuses[0].icon = Some("GFX_goal_new".into());
    let (png, report, cache, timings) = preview.focus_png(layers, &request).unwrap();
    assert!(timings.warm);
    assert!(report.missing.is_empty(), "{:?}", report.missing);
    assert_eq!(cache.gfx_files_parsed, 1, "only the new file is parsed");
    let image = hoi4_texture::pngio::decode(&png, u64::MAX).unwrap().image;
    assert_eq!(pixel(&image, 63 + 5, 63 + 40), [7, 7, 7, 255]);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_large_tree_is_scaled_under_the_pixel_ceiling() {
    let root = temporary("large");
    synthetic_game(&root);
    let focuses: Vec<FocusNode> = (0..1000)
        .map(|i| {
            let (x, y) = (i % 100 * 2, i / 100);
            let parent = if y > 0 { vec![format!("f{}", i - 100)] } else { Vec::new() };
            FocusNode { prerequisites: if parent.is_empty() { Vec::new() } else { vec![parent] }, ..node(&format!("f{i}"), x, y, &[], &[]) }
        })
        .collect();
    let assets = Assets::new(vec![LayerRoot { name: "game".into(), path: root.clone(), replace_paths: Vec::new() }]);
    let request = FocusRenderRequest { focuses, scale: 1.0, max_pixels: Some(4_000_000), language: "l_english".into() };
    let rendered = render(&assets, &request).unwrap();
    let pixels = u64::from(rendered.image.width) * u64::from(rendered.image.height);
    assert!(pixels <= 4_000_000, "{pixels}");
    assert!(rendered.report.scale < 1.0);
    assert_eq!(rendered.report.focuses.len(), 1000);
    assert_eq!(rendered.report.drawn.plaques, 1000);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn draws_the_exclusive_line_between_distant_focuses() {
    let root = temporary("exline");
    synthetic_game(&root);
    let request = FocusRenderRequest {
        focuses: vec![
            // Four columns apart on one row: line, arrows and mark.
            node("a", 0, 0, &[], &["b"]),
            node("b", 4, 0, &[], &["a"]),
            // On different rows: nothing drawn, counted.
            node("c", 6, 0, &[], &["d"]),
            node("d", 8, 1, &[], &["c"]),
            // Two columns apart: the mark only.
            node("e", 10, 0, &[], &["f"]),
            node("f", 12, 0, &[], &["e"]),
        ],
        scale: 1.0,
        max_pixels: None,
        language: "l_english".into(),
    };
    let assets = Assets::new(vec![LayerRoot { name: "game".into(), path: root.clone(), replace_paths: Vec::new() }]);
    let rendered = render(&assets, &request).unwrap();
    let image = &rendered.image;
    // The container runs from a's item + 167 to b's item + 7: 224 pixels from y = item + 52.
    let (start, finish, top) = (63 + 167, 63 + 4 * 96 + 7, 63 + 52);
    assert_eq!(finish - start, 224);
    // The line: from container + 16 to 16 short of its end, the frame's rows 7 and 8 at + 10.
    let row = top + 10 + 7;
    assert_eq!(pixel(image, start + 16, row), LINE);
    assert_eq!(pixel(image, start + 16, row + 1), LINE);
    assert_eq!(pixel(image, finish - 17, row), LINE);
    assert_eq!(pixel(image, start + 15, row), BACKGROUND);
    assert_eq!(pixel(image, finish - 16, row), BACKGROUND);
    assert_eq!(pixel(image, start + 60, row - 1), BACKGROUND);
    let lit = (start..finish).filter(|&x| pixel(image, x, row) == LINE).count();
    // 192 line pixels less the 16 the mark covers in the middle.
    assert_eq!(lit, 192 - 16);
    // The arrows at both ends (their outer pixels lie under the plaques) and the mark centred
    // over the line.
    assert_eq!(pixel(image, start + 3, top + 12), ARROW_LEFT);
    assert_eq!(pixel(image, finish - 4, top + 12), ARROW_RIGHT);
    let mark = start + (224 - 32) / 2;
    assert_eq!(pixel(image, mark + 8, row), MARK);
    assert_eq!(pixel(image, mark + 23, top + 23), MARK);
    // Only the grey line: no red line, no other frame.
    assert!(!image.rgba.chunks_exact(4).any(|p| p == LINE_RED || p == LINE_OTHER_FRAME));
    let drawn = &rendered.report.drawn;
    assert_eq!((drawn.exclusive_lines, drawn.exclusive_pairs_without_line), (1, 2));
    assert_eq!((drawn.exclusive_marks, drawn.exclusive_pairs_without_mark), (2, 1));
    assert!(rendered.report.missing.is_empty(), "{:?}", rendered.report.missing);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_mod_replaces_the_exclusive_line() {
    let root = temporary("exline-mod");
    let game = root.join("game");
    let modded = root.join("mod");
    synthetic_game(&game);
    write_png(&modded, "gfx/interface/focusview/focus_exclusive_line1.png", &line_sheet([5, 6, 7, 255]));
    let layers = vec![
        LayerRoot { name: "game".into(), path: game, replace_paths: Vec::new() },
        LayerRoot { name: "mod".into(), path: modded, replace_paths: Vec::new() },
    ];
    let request = FocusRenderRequest {
        focuses: vec![node("a", 0, 0, &[], &["b"]), node("b", 3, 0, &[], &["a"])],
        scale: 1.0,
        max_pixels: None,
        language: "l_english".into(),
    };
    let rendered = render(&Assets::new(layers), &request).unwrap();
    assert_eq!(pixel(&rendered.image, 63 + 167 + 16, 63 + 52 + 17), [5, 6, 7, 255]);
    assert_eq!(rendered.report.drawn.exclusive_lines, 1);
    fs::remove_dir_all(root).unwrap();
}

fn installed_game() -> Option<PathBuf> {
    let candidates = [
        std::env::var_os("HOI4_GAME_DIR").map(PathBuf::from),
        Some(PathBuf::from(r"C:\Program Files (x86)\Steam\steamapps\common\Hearts of Iron IV")),
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support/Steam/steamapps/common/Hearts of Iron IV")),
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".steam/steam/steamapps/common/Hearts of Iron IV")),
    ];
    candidates.into_iter().flatten().find(|p| p.join("interface/nationalfocusview.gui").is_file() && p.join("common/national_focus").is_dir())
}

/// The focuses of one tree in a game focus file, placed through `relative_position_id`; the
/// title is the id. `offset` blocks with triggers are ignored.
fn game_tree(path: &Path, tree_id: &str) -> Vec<FocusNode> {
    use hoi4_syntax::{Block, Document};
    let doc = Document::parse(fs::read(path).unwrap());
    let blocks = |block: &Block, key: &str| -> Vec<Block> {
        block.entries().filter(|e| doc.key(e).eq_ignore_ascii_case(key)).filter_map(|e| e.value.as_block()).cloned().collect()
    };
    let scalar = |block: &Block, key: &str| -> Option<String> {
        block.entries().filter(|e| doc.key(e).eq_ignore_ascii_case(key)).find_map(|e| e.value.as_scalar()).map(|t| doc.text(t).trim().to_string())
    };
    let tree = blocks(&doc.root, "focus_tree").into_iter().find(|t| scalar(t, "id").as_deref() == Some(tree_id)).expect("the tree");
    let mut nodes = Vec::new();
    let mut relative = Vec::new();
    for focus in blocks(&tree, "focus") {
        let id = scalar(&focus, "id").unwrap();
        let coordinate = |key: &str| scalar(&focus, key).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0) as i32;
        let prerequisites: Vec<Vec<String>> = blocks(&focus, "prerequisite")
            .iter()
            .map(|group| {
                group
                    .entries()
                    .filter(|e| doc.key(e).eq_ignore_ascii_case("focus"))
                    .filter_map(|e| e.value.as_scalar())
                    .map(|t| doc.text(t).to_string())
                    .collect()
            })
            .filter(|group: &Vec<String>| !group.is_empty())
            .collect();
        let exclusive = blocks(&focus, "mutually_exclusive")
            .iter()
            .flat_map(|group| {
                group
                    .entries()
                    .filter(|e| doc.key(e).eq_ignore_ascii_case("focus"))
                    .filter_map(|e| e.value.as_scalar())
                    .map(|t| doc.text(t).to_string())
                    .collect::<Vec<_>>()
            })
            .collect();
        relative.push(scalar(&focus, "relative_position_id"));
        nodes.push(FocusNode {
            id: id.clone(),
            x: coordinate("x"),
            y: coordinate("y"),
            icon: scalar(&focus, "icon"),
            title: id,
            state: FocusState::Auto,
            prerequisites,
            mutually_exclusive: exclusive,
        });
    }
    // Relative positions always point at a focus defined earlier, so one pass in order resolves them.
    for i in 0..nodes.len() {
        if let Some(anchor) = relative[i].as_deref().and_then(|a| nodes[..i].iter().position(|n| n.id == a)) {
            nodes[i].x += nodes[anchor].x;
            nodes[i].y += nodes[anchor].y;
        }
    }
    nodes
}

#[test]
fn the_installed_game_draws_its_exclusive_lines() {
    let Some(game) = installed_game() else {
        eprintln!("skipped: no installed game (set HOI4_GAME_DIR)");
        return;
    };
    let focuses = game_tree(&game.join("common/national_focus/usa.txt"), "usa_focus");
    // The pairs the GUI's container fits a line in: one row, at least three columns apart.
    let mut pairs = std::collections::BTreeSet::new();
    for node in &focuses {
        for other in &node.mutually_exclusive {
            let Some(other) = focuses.iter().find(|f| &f.id == other) else { continue };
            if node.y == other.y && (node.x - other.x).abs() >= 3 {
                pairs.insert(if node.id < other.id { (&node.id, &other.id) } else { (&other.id, &node.id) });
            }
        }
    }
    let expected = pairs.len();
    assert!(expected > 0, "the tree has exclusive pairs three or more columns apart");
    let assets = Assets::new(hoi4_preview::layers_for(Some(&game), true, &[], None));
    let rendered =
        render(&assets, &FocusRenderRequest { focuses: focuses.clone(), scale: 1.0, max_pixels: Some(400_000_000), language: "l_english".into() }).unwrap();
    let drawn = &rendered.report.drawn;
    assert_eq!(drawn.exclusive_lines, expected, "{drawn:?}");
    let exclusive_sprites = ["GFX_focus_exclusive_line1", "GFX_focus_link_exclusive"];
    assert!(!rendered.report.missing.iter().any(|m| exclusive_sprites.contains(&m.name.as_str())), "{:?}", rendered.report.missing);
    // The line's own colour, from the game's texture, lies on the line row of each pair where no
    // focus covers it.
    let sprite = assets.sprite("GFX_focus_exclusive_line1").unwrap().clone();
    let texture = assets.texture(sprite.texture.as_deref().unwrap()).unwrap();
    let colour = pixel(&texture, 8, 7);
    assert_eq!(colour[3], 255, "the line is opaque at row 7");
    let min_x = focuses.iter().map(|f| f.x).min().unwrap();
    let min_y = focuses.iter().map(|f| f.y).min().unwrap();
    let mut seen = 0;
    for node in &focuses {
        for other in &node.mutually_exclusive {
            let Some(other) = focuses.iter().find(|f| &f.id == other) else { continue };
            if node.y != other.y || other.x - node.x < 3 {
                continue;
            }
            let (lx, iy) = (63 + (node.x - min_x) * 96, 63 + (node.y - min_y) * 130);
            let (x, y) = (lx + 167 + 17, iy + 52 + 17);
            let covered = rendered.report.focuses.iter().any(|b| x >= b.x && x < b.x + b.width && y >= b.y && y < b.y + b.height);
            if !covered {
                assert_eq!(pixel(&rendered.image, x, y), colour, "line of {} and {}", node.id, other.id);
                seen += 1;
            }
        }
    }
    assert!(seen > 0, "no line point was free of focuses");
}

/// Game 1.20.3 has no `.fnt` files: the title font is a `truetypefont` whose `fontfiles` group
/// names a TrueType file. A mod's 1.20.2-style `bitmapfont` of the same name still wins.
#[test]
fn titles_draw_with_a_truetypefont_and_a_mod_bitmapfont_still_overrides_it() {
    let root = temporary("truetype-bitmap-mod");
    synthetic_game(&root);
    let gfx = fs::read_to_string(root.join("interface/test.gfx")).unwrap();
    let gfx = gfx.replace(
        "bitmapfont = { name = \"hoi_16mbs\" fontfiles = { \"gfx/fonts/test_font\" } color = 0xffffffff }",
        "truetypefont = { name = \"hoi_16mbs\" fontfiles = \"fixture_family\" size = 14 line_height = 16 baseline = 12 color = 0xffffffff border_color = 0xc7000000 outline = { blur = 0.72 spread = 3.75 } }",
    );
    fs::write(root.join("interface/test.gfx"), gfx).unwrap();
    fs::remove_file(root.join("gfx/fonts/test_font.fnt")).unwrap();
    fs::write(
        root.join("gfx/fonts/fixture.font"),
        "fontfiles = { name = \"fixture_family\" group = { languages = { \"l_english\" } files = { \"gfx/fonts/fixture_sans.ttf\" } } }",
    )
    .unwrap();
    fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/fonts/fixture_sans.ttf"), root.join("gfx/fonts/fixture_sans.ttf")).unwrap();
    let layers = vec![LayerRoot { name: "game".into(), path: root.clone(), replace_paths: Vec::new() }];
    let request =
        FocusRenderRequest { focuses: vec![node("a", 0, 0, &[], &[]), node("b", 1, 0, &[], &[])], scale: 1.0, max_pixels: None, language: "l_english".into() };
    let rendered = render(&Assets::new(layers.clone()), &request).unwrap();
    assert!(rendered.report.missing.is_empty(), "{:?}", rendered.report.missing);
    assert_eq!(rendered.report.drawn.titles, 2);
    // The title box of focus a is at item + (15, 58), 147 by 20; white face pixels inside it.
    let white = (63 + 15..63 + 15 + 147)
        .flat_map(|x| (63 + 58..63 + 78).map(move |y| (x, y)))
        .filter(|&(x, y)| pixel(&rendered.image, x, y)[..3].iter().all(|c| *c > 200))
        .count();
    assert!(white > 10, "white title pixels: {white}");

    // A glyph the font lacks is reported for the focus that shows it.
    let request = FocusRenderRequest { focuses: vec![FocusNode { title: "AZ".into(), ..node("z", 0, 0, &[], &[]) }], ..request };
    let rendered = render(&Assets::new(layers.clone()), &request).unwrap();
    assert!(rendered.report.missing.iter().any(|m| m.kind == "glyph" && m.name == "U+005A" && m.focus_ids == ["z"]), "{:?}", rendered.report.missing);

    // A mod that defines the old bitmap form of the font draws with its .fnt file.
    let modded = root.join("mod");
    fs::create_dir_all(modded.join("interface")).unwrap();
    fs::write(
        modded.join("interface/mod.gfx"),
        "bitmapfonts = { bitmapfont = { name = \"hoi_16mbs\" fontfiles = { \"gfx/fonts/mod_font\" } color = 0xffffffff } }",
    )
    .unwrap();
    write_png(&modded, "gfx/fonts/mod_font.png", &solid(8, 12, GLYPH));
    fs::write(
        modded.join("gfx/fonts/mod_font.fnt"),
        "common lineHeight=16 base=13 scaleW=8 scaleH=12 pages=1\npage id=0 file=\"mod_font.png\"\nchar id=65 x=0 y=0 width=6 height=10 xoffset=1 yoffset=3 xadvance=8 page=0 chnl=15\n",
    )
    .unwrap();
    let mut layers = layers;
    layers.push(LayerRoot { name: "mod".into(), path: modded, replace_paths: Vec::new() });
    let request = FocusRenderRequest { focuses: vec![FocusNode { title: "A".into(), ..node("a", 0, 0, &[], &[]) }], ..request };
    let rendered = render(&Assets::new(layers), &request).unwrap();
    assert!(rendered.report.missing.is_empty(), "{:?}", rendered.report.missing);
    // The bitmap glyph is a solid 6 by 10 block centred in the title box.
    assert_eq!(pixel(&rendered.image, 63 + 15 + 147 / 2, 63 + 58 + 2 + 3 + 5), GLYPH);
    fs::remove_dir_all(root).unwrap();
}
