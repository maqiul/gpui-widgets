//! 宽字符占位格矩阵（0.3.8 ⑤）：中文行要按「字」复制、按「字」搜索、按「字」编辑。
//!
//! 0.3.7 及以前，宽字符右半格只是一个普通空格：它既进绘制 run（整行右移半格），
//! 又进导出文本（复制「查看告警」得到「查 看 告 警」），搜索串里也被插进空格
//! （中文关键词永远搜不到），选区头部还夹在 `cols - 1`（拖到行尾选不中最后一列）。
//! 现在右半格是带标志的占位符：绘制与导出跳过它，锚点夹 `cols - 1`、头部夹 `cols`。
//!
//! 这里跑真 Terminal 实体（`TestAppContext` + 窗口），只从公开 API 断言行为；
//! 纯函数口径（`fix_spacers` / `cells_text` / `caret_grid` / `caret_width` / `sel_col` /
//! `snap_sel_col`）在 `src/custom/terminal.rs` 的模块内测试里覆盖。
//!
//! 0.3.9 起补上 ⑥：选区端点落在宽字符**右半格**时按整字取整——起点并回整字之前、
//! 终点（开区间右端）并到整字之后。归整按**区间几何**而非锚点/头部角色，所以正反拖逐字相同；
//! 下面的拖拽用例走真实鼠标事件链，网格位置由 `calibrate_grid` 现场标定。

use gpui::{
    AvailableSpace, Entity, IntoElement, Modifiers, MouseButton, Pixels, Point, TestAppContext,
    VisualTestContext, point, px, size,
};
use gpui_widgets::Terminal;

/// 起一个固定网格的终端窗口，把 `bytes` 当 PTY 输出喂进去，再交给 `run` 断言。
fn with_terminal(
    cols: usize,
    rows: usize,
    bytes: &str,
    run: impl FnOnce(&Entity<Terminal>, &mut TestAppContext),
) {
    let mut cx = TestAppContext::single();
    let (terminal, _vcx) =
        cx.add_window_view(|_window, cx| Terminal::new(cx).id("wide-matrix").cols(cols).rows(rows));
    terminal.update(&mut cx, |term, cx| term.write(bytes.as_bytes(), cx));
    cx.run_until_parked();
    run(&terminal, &mut cx);
}

fn trim_blank_tail(s: &str) -> String {
    let mut lines: Vec<&str> = s.split('\n').collect();
    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

/// 全缓冲文本，掐掉尾部空行：`buffer_text` 把屏上每个空行都算一行，
/// 用例只关心写过的内容，空行噪声不该和各例的 rows 配置耦合。
fn text(terminal: &Entity<Terminal>, cx: &mut TestAppContext) -> String {
    trim_blank_tail(&terminal.read_with(cx, |term, _| term.buffer_text()))
}

/// 程序化选区（绝对坐标，头部是开区间右端），返回复制文本。
fn copy(
    terminal: &Entity<Terminal>,
    cx: &mut TestAppContext,
    anchor: (usize, usize),
    head: (usize, usize),
) -> Option<String> {
    terminal.update(cx, |term, cx| term.set_selection(anchor, head, cx));
    terminal.read_with(cx, |term, _| {
        term.selection_text().map(|s| trim_blank_tail(&s))
    })
}

fn hits(terminal: &Entity<Terminal>, q: &str, cx: &mut TestAppContext) -> usize {
    terminal.update(cx, |term, cx| term.set_search(q, cx));
    terminal.read_with(cx, |term, _| term.search_matches())
}

// ---------------- ⑥：真实鼠标拖拽的整字归整 ----------------

/// 测试平台不公开 `cell_w`（值来自 `NoopTextSystem` 的字体度量），所以先用一次拖拽把网格标定出来。
/// 标定必须跑在**纯 ASCII 行**上，两个原因：
/// 1. 没有占位格 ⇒ 复制字数从 1 变 2 的两个跳变点正好差一格 ⇒ `cell_w = x2 - x1`、`left = x1 - cell_w`。
///    （若在中文行上标定，跳变点位置本身取决于落点归整，标定就会被被测行为污染。）
/// 2. 落点在整数格边界上，不受任何归整口径影响。
fn calibrate_grid(vcx: &mut VisualTestContext, terminal: &Entity<Terminal>) -> (f32, f32) {
    let mods = Modifiers::default();
    let origin = point(px(2.), px(2.));
    vcx.simulate_mouse_move(origin, None::<MouseButton>, mods);
    vcx.simulate_mouse_down(origin, MouseButton::Left, mods);
    let mut x1 = None;
    let mut x2 = None;
    for x in 2..600i32 {
        vcx.simulate_mouse_move(point(px(x as f32), px(2.)), Some(MouseButton::Left), mods);
        let n = terminal
            .read_with(vcx, |term, _| term.selection_text())
            .map(|s| s.chars().count())
            .unwrap_or(0);
        if n == 1 && x1.is_none() {
            x1 = Some(x as f32);
        }
        if n == 2 {
            x2 = Some(x as f32);
            break;
        }
    }
    // 收尾原地按放一次：锚点 == 头部，松开即清空选区，别把标定用的选区留给用例。
    vcx.simulate_mouse_up(origin, MouseButton::Left, mods);
    let (x1, x2) = (
        x1.expect("跨过第 1 格应复制出一个字符"),
        x2.expect("跨过第 2 格应复制出两个字符"),
    );
    let cell_w = x2 - x1;
    (x1 - cell_w, cell_w)
}

/// 第 `col` 格的中点：`col` 为偶数是宽字符左半格，奇数是右半格（占位格）。
fn col_center(grid: (f32, f32), col: usize) -> Point<Pixels> {
    let (left, cell_w) = grid;
    point(px(left + cell_w * (col as f32 + 0.5)), px(2.))
}

/// 已绘制好的终端窗口 + 网格标定，供拖拽用例直接取用：先喂一行 ASCII 标定，再覆写成用例内容。
fn with_drag_terminal(
    cols: usize,
    rows: usize,
    bytes: &str,
    run: impl FnOnce(&Entity<Terminal>, &mut VisualTestContext, (f32, f32)),
) {
    let mut cx = TestAppContext::single();
    let (terminal, vcx) = cx.add_window_view(|_window, cx| {
        Terminal::new(cx)
            .id("drag-wide")
            .cols(cols)
            .rows(rows)
    });
    terminal.update(vcx, |term, cx| {
        term.write(b"0123456789abcdefghij", cx)
    });
    // 必须先画一帧，鼠标回调才挂得上。
    vcx.draw(
        point(px(0.), px(0.)),
        size(
            AvailableSpace::Definite(px(800.)),
            AvailableSpace::Definite(px(600.)),
        ),
        |_window, _cx| terminal.clone().into_any_element(),
    );
    let grid = calibrate_grid(vcx, &terminal);
    terminal.update(vcx, |term, cx| {
        term.write(b"\x1b[2J\x1b[H", cx);
        term.write(bytes.as_bytes(), cx);
    });
    run(&terminal, vcx, grid);
}

/// 一次完整拖拽（按下 → 拖动 → 松开）后的复制文本。
fn copy_drag(
    terminal: &Entity<Terminal>,
    vcx: &mut VisualTestContext,
    from: Point<Pixels>,
    to: Point<Pixels>,
) -> Option<String> {
    let mods = Modifiers::default();
    vcx.simulate_mouse_move(from, None::<MouseButton>, mods);
    vcx.simulate_mouse_down(from, MouseButton::Left, mods);
    vcx.simulate_mouse_move(to, Some(MouseButton::Left), mods);
    vcx.simulate_mouse_up(to, MouseButton::Left, mods);
    terminal.read_with(vcx, |term, _| term.selection_text())
}

#[test]
fn drag_starting_on_a_right_half_keeps_that_char() {
    // 第 0 个字的右半格（col 1）按下，拖到第 2 个字的左半格（col 4）松手：
    // 起点必须并回整字之前，否则「看着从第 0 个字开始选，粘出来少了它」。
    with_drag_terminal(10, 2, "中中中中中\r\n", |terminal, vcx, grid| {
        assert_eq!(
            copy_drag(terminal, vcx, col_center(grid, 1), col_center(grid, 4)).as_deref(),
            Some("中中"),
            "从右半格按下要连整个字一起选上"
        );
    });
}

#[test]
fn forward_and_backward_drag_over_the_same_span_agree() {
    // 同一视觉范围 [第 1 格中点, 第 5 格中点]（第 1 个字的左半 ↔ 第 2 个字的右半）：
    // 归整必须按「区间几何」而不是「锚点/头部角色」，否则反向拖会少一个字。
    with_drag_terminal(10, 2, "中中中中中\r\n", |terminal, vcx, grid| {
        let a = col_center(grid, 2);
        let b = col_center(grid, 5);
        let forward = copy_drag(terminal, vcx, a, b);
        let backward = copy_drag(terminal, vcx, b, a);
        assert_eq!(forward.as_deref(), backward.as_deref(), "正反拖必须逐字相同");
        assert_eq!(forward.as_deref(), Some("中中"), "覆盖第 1、2 两个字");
    });
}

#[test]
fn drag_ending_on_a_right_half_ends_after_the_whole_char() {
    // 头部落在第 0 个字的右半格（col 1）：开区间右端并到 col 2，
    // 于是绘制铺满两格（半字色块不可能出现），导出仍以该字结尾。
    with_drag_terminal(10, 2, "中中中中中\r\n", |terminal, vcx, grid| {
        let text = copy_drag(terminal, vcx, col_center(grid, 0), col_center(grid, 1));
        assert_eq!(text.as_deref(), Some("中"));
        // 再往右半格推一格（col 3 = 第 1 个字的右半）：应同时拿到第 0、1 两个字。
        assert_eq!(
            copy_drag(terminal, vcx, col_center(grid, 0), col_center(grid, 3)).as_deref(),
            Some("中中")
        );
    });
}

#[test]
fn mixed_row_drag_snaps_to_char_boundaries() {
    // ASCII 前缀 + 中文：`[ warn ]` 占 0..7 列、空格 8 列，「磁」在 9 列（占位格 10）。
    // 标定跑在 ASCII 行上（见 `calibrate_grid`），用例内容随后覆写回第 0 行。
    with_drag_terminal(20, 2, "[ warn ] 磁盘写满\r\n", |terminal, vcx, grid| {
        // 从「磁」的右半格（col 10）按下拖到行尾：整字都要在选区里。
        let text = copy_drag(terminal, vcx, col_center(grid, 10), col_center(grid, 18));
        assert_eq!(text.as_deref(), Some("磁盘写满"));
    });
}

#[test]
fn ascii_row_drag_is_unchanged() {
    // 纯 ASCII 行没有占位格，归整不得改变任何行为（含拖到行尾选中最后一列）。
    with_drag_terminal(10, 2, "0123456789\r\n", |terminal, vcx, grid| {
        assert_eq!(
            copy_drag(terminal, vcx, col_center(grid, 2), col_center(grid, 5)).as_deref(),
            Some("234")
        );
        assert_eq!(
            copy_drag(terminal, vcx, col_center(grid, 0), col_center(grid, 400)).as_deref(),
            Some("0123456789"),
            "拖过行尾仍要覆盖最后一列"
        );
    });
}

#[test]
fn cjk_row_copies_without_interleaved_spaces() {
    // 宿主复现串 1。
    with_terminal(20, 2, "查看告警\r\n", |terminal, cx| {
        assert_eq!(
            copy(terminal, cx, (0, 0), (0, 12)).as_deref(),
            Some("查看告警"),
            "整行复制不该在每个汉字后插空格"
        );
        assert_eq!(text(terminal, cx), "查看告警");
    });
}

#[test]
fn mixed_prefix_survives_selection() {
    // 宿主复现串 2：ASCII 前缀 + 中文混排。
    with_terminal(20, 2, "[ warn ] 磁盘写满\r\n", |terminal, cx| {
        assert_eq!(
            copy(terminal, cx, (0, 0), (0, 20)).as_deref(),
            Some("[ warn ] 磁盘写满")
        );
        assert_eq!(text(terminal, cx), "[ warn ] 磁盘写满");
    });
}

#[test]
fn drag_past_the_row_end_selects_the_last_column() {
    // 走真实鼠标事件链（prepaint 注册回调 → mousedown 锚点 → mousemove 头部），
    // 光靠 set_selection 测不到 `cell_from` 的夹取：0.3.7 的头部夹在 cols - 1，
    // 拖过行尾也拿不到最后一列。
    let mut cx = TestAppContext::single();
    let (terminal, vcx) = cx.add_window_view(|_window, cx| {
        Terminal::new(cx)
            .id("drag")
            .cols(10)
            .rows(2)
    });
    // 窗口是 maximized 的测试窗口，元素宽度 relative(1.)，故 800 宽足以落在行尾之外。
    terminal.update(vcx, |term, cx| term.write(b"123456789X\r\n", cx));
    // 必须先绘制一帧，鼠标回调才挂得上（run_until_parked 不跑 on_next_frame）。
    vcx.draw(
        point(px(0.), px(0.)),
        size(AvailableSpace::Definite(px(800.)), AvailableSpace::Definite(px(600.))),
        |_window, _cx| terminal.clone().into_any_element(),
    );
    let start = point(px(2.), px(2.));
    let past_end = point(px(790.), px(2.));
    let mods = Modifiers::default();
    vcx.simulate_mouse_move(start, None::<MouseButton>, mods);
    vcx.simulate_mouse_down(start, MouseButton::Left, mods);
    vcx.simulate_mouse_move(past_end, Some(MouseButton::Left), mods);
    vcx.simulate_mouse_up(past_end, MouseButton::Left, mods);
    assert_eq!(
        terminal.read_with(vcx, |term, _| term.selection_text()).as_deref(),
        Some("123456789X"),
        "拖过行尾要覆盖最后一列"
    );

    // 锚点与头部分开夹：从行尾外按下（锚点夹到 cols - 1）再拖一点（头部可到 cols），
    // 正好只覆盖最后一列。
    let far_right = point(px(790.), px(2.));
    let further = point(px(795.), px(2.));
    vcx.simulate_mouse_move(far_right, None::<MouseButton>, mods);
    vcx.simulate_mouse_down(far_right, MouseButton::Left, mods);
    vcx.simulate_mouse_move(further, Some(MouseButton::Left), mods);
    vcx.simulate_mouse_up(further, MouseButton::Left, mods);
    assert_eq!(
        terminal.read_with(vcx, |term, _| term.selection_text()).as_deref(),
        Some("X"),
        "锚点该停在最后一格，头部允许等于 cols"
    );
}

#[test]
fn partial_cjk_selection_snaps_to_whole_chars() {
    with_terminal(20, 2, "查看告警\r\n", |terminal, cx| {
        // 起点落在「查」的右半格：整字并回选区，不能出现半个字色块、也不能少拷这个字。
        assert_eq!(copy(terminal, cx, (0, 1), (0, 7)).as_deref(), Some("查看告警"));
        // 起点落在「告」的右半格：同理并回「告」。
        assert_eq!(copy(terminal, cx, (0, 5), (0, 8)).as_deref(), Some("告警"));
        // 终点落在宽字符中间：切到「看」的右半格，右端并到整字之后。
        assert_eq!(copy(terminal, cx, (0, 0), (0, 3)).as_deref(), Some("查看"));
        // 两端都正好落在字边界上时不动：开区间右端停在「警」的左半格 = 不含它。
        assert_eq!(copy(terminal, cx, (0, 4), (0, 6)).as_deref(), Some("告"));
    });
}

#[test]
fn selection_head_reaches_last_column() {
    // 头部可以等于 cols（开区间右端），否则最后一列永远选不到。
    with_terminal(10, 2, "123456789X\r\n", |terminal, cx| {
        assert_eq!(
            copy(terminal, cx, (0, 0), (0, 10)).as_deref(),
            Some("123456789X")
        );
        assert_eq!(copy(terminal, cx, (0, 8), (0, 10)).as_deref(), Some("9X"));
        assert_eq!(copy(terminal, cx, (0, 9), (0, 10)).as_deref(), Some("X"));
    });
}

#[test]
fn multiline_cjk_copy_joins_with_newlines() {
    with_terminal(20, 2, "第一行\r\n第二行\r\n", |terminal, cx| {
        assert_eq!(
            copy(terminal, cx, (0, 0), (1, 20)).as_deref(),
            Some("第一行\n第二行")
        );
    });
}

#[test]
fn select_all_covers_full_width_cjk_rows() {
    with_terminal(20, 2, "一二三四五六七八九十\r\n末行\r\n", |terminal, cx| {
        terminal.update(cx, |term, cx| term.select_all(cx));
        assert_eq!(
            terminal
                .read_with(cx, |term, _| term.selection_text())
                .map(|s| s
                    .lines()
                    .filter(|line| !line.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n")),
            Some("一二三四五六七八九十\n末行".to_string())
        );
    });
}

#[test]
fn buffer_tail_drops_spacer_spaces() {
    // 结尾不带 \r\n：免得把首行顶进回滚缓冲，两行内容都留在屏上。
    with_terminal(20, 3, "抬头\r\n中文内容", |terminal, cx| {
        // tail 取的是网格末尾 N 行（含光标所在空行），再去首尾空行 ⇒ 要覆盖两行内容得给 3。
        assert_eq!(
            terminal.read_with(cx, |term, _| term.buffer_tail(3)),
            "抬头\n中文内容"
        );
        assert_eq!(terminal.read_with(cx, |term, _| term.buffer_tail(2)), "中文内容");
    });
}

#[test]
fn cjk_keyword_is_searchable() {
    // 40 列：整句放不下会软换行，跨物理行的匹配按 xterm 口径本就不计。
    with_terminal(40, 2, "磁盘使用率过高，请查看告警详情\r\n", |terminal, cx| {
        assert_eq!(text(terminal, cx), "磁盘使用率过高，请查看告警详情");
        assert_eq!(hits(terminal, "告警", cx), 1, "中文关键词要能命中");
        assert_eq!(hits(terminal, "查看告警", cx), 1, "跨多字中文串要能命中");
        assert_eq!(hits(terminal, "盘使用", cx), 1);
        assert_eq!(hits(terminal, "磁盘使用率过高，请查看告警详情", cx), 1);
        assert_eq!(hits(terminal, "不存在", cx), 0);
        assert_eq!(hits(terminal, "请", cx), 1);
    });
}

#[test]
fn repeated_cjk_matches_count_once_per_occurrence() {
    // 「警告」里没有「告警」（警在告之前），真正的两处是「磁盘告警」「另有告警」。
    with_terminal(40, 2, "警告：磁盘告警，另有告警两条\r\n", |terminal, cx| {
        assert_eq!(hits(terminal, "告警", cx), 2);
    });
}

#[test]
fn ascii_search_is_unchanged() {
    with_terminal(20, 2, "error: disk full\r\n", |terminal, cx| {
        assert_eq!(hits(terminal, "disk", cx), 1);
        assert_eq!(hits(terminal, "DISK", cx), 1, "大小写不敏感照旧");
        assert_eq!(hits(terminal, "zzz", cx), 0);
    });
}

#[test]
fn erase_line_from_a_wide_char_start_drops_the_whole_char() {
    // ESC[1;3H = 列 2 = 「文」的左半格，EL0 从这里擦到行尾。
    with_terminal(20, 2, "中文测试\r\n", |terminal, cx| {
        terminal.update(cx, |term, cx| term.write(b"\x1b[1;3H\x1b[0K", cx));
        assert_eq!(text(terminal, cx), "中");
        assert_eq!(hits(terminal, "测试", cx), 0);
    });
}

#[test]
fn erase_after_a_cjk_pair_leaves_no_stale_spacer() {
    // ESC[1;5H = 列 4 = 「测」的左半格：「中文」整对保留，后续全清。
    with_terminal(20, 2, "中文测试\r\n", |terminal, cx| {
        terminal.update(cx, |term, cx| term.write(b"\x1b[1;5H\x1b[0K", cx));
        assert_eq!(text(terminal, cx), "中文");
        assert_eq!(
            copy(terminal, cx, (0, 0), (0, 20)).as_deref(),
            Some("中文"),
            "擦除之后区间里不能残留占位空格"
        );
        assert_eq!(hits(terminal, "中文", cx), 1);
    });
}

#[test]
fn erase_starting_on_a_right_half_does_not_orphan_it() {
    // 擦除区间从「文」的右半格起：占位标志重算后「文」仍可导出、可搜。
    with_terminal(20, 2, "中文AB\r\n", |terminal, cx| {
        terminal.update(cx, |term, cx| term.write(b"\x1b[1;4H\x1b[0K", cx));
        assert_eq!(text(terminal, cx), "中文");
        assert_eq!(hits(terminal, "文A", cx), 0, "A 已被擦掉");
        assert_eq!(hits(terminal, "中文", cx), 1);
    });
}

#[test]
fn dch_shift_keeps_real_chars_visible() {
    // DCH 左移一格：「中」被移出，后面的字符不能因此消失或粘连。
    with_terminal(20, 2, "中文AB\r\n", |terminal, cx| {
        terminal.update(cx, |term, cx| term.write(b"\x1b[1;1H\x1b[1P", cx));
        assert_eq!(text(terminal, cx), " 文AB");
        assert_eq!(hits(terminal, "文AB", cx), 1);
    });
}

#[test]
fn ich_shifts_wide_pairs_as_whole_chars() {
    // ICH 插两格空白：宽字符整体右移，占位符跟着走，文本不丢字。
    with_terminal(20, 2, "中文A\r\n", |terminal, cx| {
        terminal.update(cx, |term, cx| term.write(b"\x1b[1;1H\x1b[2@", cx));
        assert_eq!(text(terminal, cx), "  中文A");
        assert_eq!(hits(terminal, "中文A", cx), 1);
    });
}

#[test]
fn ich_odd_count_does_not_break_pairs() {
    with_terminal(20, 2, "中文A\r\n", |terminal, cx| {
        terminal.update(cx, |term, cx| term.write(b"\x1b[1;1H\x1b[1@", cx));
        // 奇数插入把「中」推到奇数列，占位标志重算后仍不吞字。
        assert_eq!(text(terminal, cx).trim_start(), "中文A");
        assert_eq!(hits(terminal, "中文", cx), 1);
    });
}

#[test]
fn overwrite_right_half_follows_vte_and_keeps_the_rest() {
    // 光标绝对定位到宽字符右半格再打字：让出左半格，新字符必须可见可拷。
    with_terminal(20, 2, "中文\r\n", |terminal, cx| {
        terminal.update(cx, |term, cx| term.write(b"\x1b[1;2HX", cx));
        assert_eq!(text(terminal, cx), " X文");
        assert_eq!(copy(terminal, cx, (0, 0), (0, 20)).as_deref(), Some(" X文"));
    });
}

#[test]
fn narrow_char_over_a_wide_char_frees_its_right_half() {
    // 覆盖掉「中」之后，它的右半格必须能正常显示后续内容。
    with_terminal(20, 2, "中文\r\n", |terminal, cx| {
        terminal.update(cx, |term, cx| term.write(b"\x1b[1;1Hab", cx));
        assert_eq!(text(terminal, cx), "ab文");
        assert_eq!(hits(terminal, "ab", cx), 1);
    });
}

#[test]
fn resize_to_odd_columns_keeps_every_cjk_char() {
    // 窄列 + 软换行：折行点落在宽字符中间时整体下移，不能出现半个字或丢字。
    with_terminal(20, 6, "一二三四五六七八\r\n", |terminal, cx| {
        assert_eq!(text(terminal, cx), "一二三四五六七八");
        terminal.update(cx, |term, cx| term.resize(5, 6, cx));
        assert_eq!(text(terminal, cx).replace('\n', ""), "一二三四五六七八");
        terminal.update(cx, |term, cx| term.resize(20, 6, cx));
        assert_eq!(text(terminal, cx), "一二三四五六七八");
        assert_eq!(hits(terminal, "六七八", cx), 1);
    });
}

#[test]
fn wide_char_at_last_column_wraps_instead_of_splitting() {
    // 4 列：「中」落在第 3 列时整字换行，末列不留半个字。
    with_terminal(4, 4, "abc中\r\n", |terminal, cx| {
        assert_eq!(text(terminal, cx), "abc\n中");
        assert_eq!(
            copy(terminal, cx, (0, 0), (1, 4)).as_deref(),
            Some("abc\n中")
        );
    });
}

#[test]
fn ascii_only_rows_are_unchanged() {
    // 无宽字符时行为与 0.3.7 完全一致（导出、选区、搜索都不该有副作用）。
    with_terminal(16, 4, "hello world\r\nsecond line\r\n", |terminal, cx| {
        assert_eq!(text(terminal, cx), "hello world\nsecond line");
        assert_eq!(
            copy(terminal, cx, (0, 0), (1, 16)).as_deref(),
            Some("hello world\nsecond line")
        );
        assert_eq!(hits(terminal, "line", cx), 1);
    });
}

#[test]
fn full_width_punctuation_and_kanji_count_as_wide() {
    with_terminal(20, 2, "ＦＵ（１）中文\r\n", |terminal, cx| {
        assert_eq!(text(terminal, cx), "ＦＵ（１）中文");
        assert_eq!(
            copy(terminal, cx, (0, 0), (0, 20)).as_deref(),
            Some("ＦＵ（１）中文")
        );
        assert_eq!(hits(terminal, "（１）", cx), 1);
    });
}

#[test]
fn scrolled_history_exports_clean() {
    // 滚入回滚缓冲的行和屏上行走同一套导出。
    with_terminal(20, 2, "第一行\r\n第二行\r\n第三行\r\n", |terminal, cx| {
        assert_eq!(text(terminal, cx), "第一行\n第二行\n第三行");
        terminal.update(cx, |term, cx| term.set_scroll_offset(2, cx));
        assert_eq!(text(terminal, cx), "第一行\n第二行\n第三行");
        assert_eq!(
            copy(terminal, cx, (0, 0), (2, 20)).as_deref(),
            Some("第一行\n第二行\n第三行"),
            "滚动后按绝对行取文仍要连着中文"
        );
    });
}
