//! GPUI 图形界面: 框选半透明白蒙版.
//!
//! 按职责拆开, `MaskToolApp` 仍是唯一状态机:
//! - `types` 常量/枚举/变换
//! - `picker` 浮动取色器
//! - `tools` 工具模式与撤重
//! - `io` 加载/导出
//! - `canvas` 画布交互
//! - `chrome` 工具栏与侧栏

mod blocks;
mod brush_sprite;
mod canvas;
mod chrome;
mod guides;
mod io;
mod lod;
mod picker;
mod tools;
mod types;

pub(crate) use blocks::BlockHitZone;
pub use blocks::{
    rgb_to_render_image, rgb_to_render_image_capped, rgba_to_render_image_capped, BlockBgTile,
    BlockTile, PieceDisk, PieceRaster,
};
pub(crate) use brush_sprite::{paint_brush_vector, OverlayPaint};
pub use guides::GuideHostCmd;
pub(crate) use lod::PieceDetail;
pub(crate) use types::*;

/// 物理左键是否还按着. 非 Windows 对不上按键时返回 true, 避免把拖动误判成已经松开.
pub(crate) fn left_button_is_down() -> bool {
    #[cfg(windows)]
    {
        gpui_windows::left_button_is_down()
    }
    #[cfg(target_os = "macos")]
    {
        macos_left_button_is_down()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        true
    }
}

/// `NSEvent.pressedMouseButtons` 的 bit 0 是物理左键. 读不到时保持按住, 避免误结束拖动.
#[cfg(target_os = "macos")]
fn macos_left_button_is_down() -> bool {
    #[link(name = "objc", kind = "dylib")]
    extern "C" {
        fn objc_getClass(name: *const i8) -> *mut std::ffi::c_void;
        fn sel_registerName(name: *const i8) -> *mut std::ffi::c_void;
        fn objc_msgSend(cls: *mut std::ffi::c_void, sel: *mut std::ffi::c_void) -> usize;
    }
    unsafe {
        let class = objc_getClass(c"NSEvent".as_ptr());
        if class.is_null() {
            return true;
        }
        let sel = sel_registerName(c"pressedMouseButtons".as_ptr());
        let bits = objc_msgSend(class, sel);
        bits & 1 != 0
    }
}

fn gpu_tex_bytes(img: &RenderImage) -> u64 {
    let sz = img.size(0);
    let w = (sz.width.0 as i32).max(0) as u64;
    let h = (sz.height.0 as i32).max(0) as u64;
    w.saturating_mul(h).saturating_mul(4)
}

#[derive(Clone, Debug, Default)]
pub struct MaskMemory {
    pub rgb: u64,
    pub tiles_rgb: u64,
    pub tiles_gpu: u64,
    pub bg_rgb: u64,
    pub bg_gpu: u64,
    pub render_gpu: u64,
    pub gpu_drop: u64,
    pub picker_gpu: u64,
    pub tile_n: usize,
}

impl MaskMemory {
    pub fn total(&self) -> u64 {
        self.rgb
            + self.tiles_rgb
            + self.tiles_gpu
            + self.bg_rgb
            + self.bg_gpu
            + self.render_gpu
            + self.gpu_drop
            + self.picker_gpu
    }
}

pub(crate) use std::collections::{HashMap, HashSet};
pub(crate) use std::path::PathBuf;
pub(crate) use std::sync::Arc;

pub(crate) use gpui::{
    actions, canvas, div, point, prelude::*, px, quad, relative, rgb, size, App, Bounds,
    ContentMask, Context, Corners, CursorStyle, Entity, ExternalPaths, FocusHandle, Focusable,
    InteractiveElement, IntoElement, KeyBinding, LineCap, LineJoin, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, PathBuilder, PathStyle, PinchEvent, Pixels, Point, Render,
    RenderImage, ScrollDelta, ScrollEvent, SharedString, StatefulInteractiveElement,
    StrokeOptions, Styled,
    Window, WindowBounds, WindowOptions,
};
pub(crate) use image::{Frame, ImageBuffer, Rgb, RgbaImage};
pub(crate) use smallvec::smallvec;

pub(crate) use crate::color_prefs::{
    hsv_to_rgb, rgb_to_hsv, MaskColorPrefs, DEFAULT_BRUSH_OPACITY, RECENT_COLORS_MAX,
};
pub use crate::guide::GuideState;
pub(crate) use crate::layout::BlockAdjust;
pub(crate) use crate::mask::{
    default_export_path, export_masked, first_image_in_paths, is_image_path, new_id, MaskRect,
    DEFAULT_MASK_OPACITY,
};

actions!(
    mask_tool,
    [
        OpenFile,
        ExportImage,
        FitView,
        DeleteSelected,
        ClearMasks,
        SelectAll,
        ToggleDrawMode,
        TogglePanMode,
        ToggleBrushMode,
        TogglePolyMode,
        CancelPolyDraft,
        Undo,
        Redo
    ]
);

/// 对开拖动开始时的画布补齐和谱面摆放. 拖动中用它抵消负坐标平移和底色居中,
/// 没被拖到的那一页才留在原地.
#[derive(Clone, Copy)]
struct SpreadDragPin {
    pad_x: i64,
    pad_y: i64,
    hoff: i64,
    voff: i64,
    content_scale: f32,
}

pub struct MaskToolApp {
    focus_handle: FocusHandle,
    image_path: Option<PathBuf>,
    /// 按图片路径缓存蒙版, 切换页时恢复
    page_masks: std::collections::HashMap<PathBuf, Vec<MaskRect>>,
    rgb_image: Option<ImageBuffer<Rgb<u8>, Vec<u8>>>,
    render_image: Option<Arc<RenderImage>>,
    /// 待宿主 `drop_image` 的旧 GPU 贴图 (嵌入时本 entity 不一定走 `Render`).
    gpu_drop: Vec<Arc<RenderImage>>,
    img_w: u32,
    img_h: u32,
    masks: Vec<MaskRect>,
    selected: HashSet<String>,
    /// 变更前快照栈 (Ctrl+Z)
    undo_stack: Vec<UndoSnapshot>,
    /// 撤销后快照栈 (Ctrl+Y)
    redo_stack: Vec<UndoSnapshot>,
    /// 按组合/页面会话持久化的撤重历史 (切走再回来仍可撤)
    histories: std::collections::HashMap<String, MaskHistory>,
    /// 框选/折线默认色与透明度
    mask_color: [u8; 3],
    mask_opacity: f32,
    /// 画笔默认色与透明度 (默认不透明)
    brush_color: [u8; 3],
    brush_opacity: f32,
    recent_colors: Vec<[u8; 3]>,
    mode: ToolMode,
    zoom: f32,
    pan: Point<f32>,
    user_zoomed: bool,
    view_bounds: Bounds<Pixels>,
    opacity_track: Bounds<Pixels>,
    brush_size_track: Bounds<Pixels>,
    sb_bounds: Bounds<Pixels>,
    hue_bounds: Bounds<Pixels>,
    /// 侧栏与色块锚点 (供选色悬浮窗定位)
    side_bounds: Bounds<Pixels>,
    /// 选色悬浮层自身 bounds (与 `left`/`top` 同一坐标系, 避免 padding 偏移)
    picker_layer_bounds: Bounds<Pixels>,
    mask_swatch_bounds: Bounds<Pixels>,
    brush_swatch_bounds: Bounds<Pixels>,
    /// 画笔直径 (图像像素), 半径 = size/2.
    brush_size: f32,
    color_picker_open: bool,
    color_picker_target: ColorPickerTarget,
    picker_h: f32,
    picker_s: f32,
    picker_v: f32,
    sb_image: Option<Arc<RenderImage>>,
    hue_image: Option<Arc<RenderImage>>,
    /// 调色盘 RGB 三通道文本框
    rgb_r_input: Entity<apply_bg::text_input::TextInput>,
    rgb_g_input: Entity<apply_bg::text_input::TextInput>,
    rgb_b_input: Entity<apply_bg::text_input::TextInput>,
    /// 正在从 HSV 回写 RGB 文本, 避免 observe 回环
    rgb_syncing: bool,
    /// 取色器: 已按下, 在左侧图上预览/单击确认
    eyedropper_armed: bool,
    /// 进入取色前的 HSV + RGB, Esc/右键取消时还原
    eyedropper_backup: Option<(f32, f32, f32, [u8; 3])>,
    /// 折线草稿顶点 (图像坐标); 非空表示正在勾形.
    poly_draft: Option<Vec<(f32, f32)>>,
    /// 折线橡皮筋终点 (当前鼠标图像坐标).
    poly_cursor: Option<(f32, f32)>,
    /// 画笔圆形光标中心 (图像坐标); 仅 Brush 模式跟踪.
    brush_cursor: Option<(f32, f32)>,
    /// 透明度拖动时是否已为「改选中项」压过撤销栈.
    opacity_undid: bool,
    drag: Option<DragKind>,
    /// 工具栏按钮按下时的 id. 松开落在同一按钮上才触发, 拖出画布后松手不会误点.
    toolbar_press: Option<SharedString>,
    status: SharedString,
    hint: SharedString,
    /// 嵌入宿主时侧栏宽度 (0 = 用默认 280)
    embed_side_width: f32,
    /// 嵌入会话键 (组内成员); 与 path 二选一标识当前图
    session_key: Option<String>,
    /// 偏好变更回调标记: 宿主可在 notify 后 flush 到 doc/appdata
    prefs_dirty: bool,
    /// 「组合分块」各成员原始高度 (未应用位置/尺寸微调), 与 `block_layout`
    /// 一起换算命中测试/叠加线坐标; 实际像素拼接 (含底色合成) 由宿主负责.
    pub(crate) block_heights: Vec<(String, u32)>,
    /// 对开组合: 块左右并排, 本体拖动写 `shift_x` / `shift_y` 并进入成片.
    pub(crate) spread: bool,
    /// 对开左右对称, 默认开. 拖一页时另一页走相反的横向位移.
    /// 关掉后只移动被拖的那一页, 另一页留在原地.
    pub(crate) spread_mirror_x: bool,
    /// 本次对开拖动开始时的补齐与摆放, 见 `SpreadDragPin`.
    spread_drag_pin: Option<SpreadDragPin>,
    /// 对开各块逻辑宽 (region_id, 宽). 贴图到达前用来算画布.
    piece_widths: Vec<(String, u32)>,
    /// 当前块位置/尺寸微调 (拖动时实时更新; 宿主按需 pull 持久化并重算).
    pub(crate) block_layout: Vec<BlockAdjust>,
    /// 组合拼合图在当前画布中的纵向偏移 (底色合成居中时非 0).
    block_voff: i64,
    /// 组合拼合图在当前画布中的横向偏移 (底色合成左右补边时非 0).
    block_hoff: i64,
    /// 拖动分块时 GPU 贴图预览用的底色裁切原点; 与 `apply_bg::process::preview_frame` 一致.
    block_bg_left: u32,
    block_bg_top: u32,
    block_shows_bg: bool,
    /// 谱面相对底色页面的缩放. 谱面高于页面时 < 1, 只缩小内部块, 不放大
    /// 底色; 无底色或尚未越过按宽定高分界时为 1.
    pub(crate) content_scale: f32,
    /// 各分块原始裁切的 GPU 贴图 (加载时上传一次, 拖动时只改绘制位置,
    /// 不再每帧把整张预览图重新上传图集).
    pub(crate) block_tiles: Vec<BlockTile>,
    /// 窗口物理像素 / 逻辑像素. 视口 LOD 按它把缩略图密度换算到屏幕.
    device_scale: f32,
    /// `SCORE_SYNC_TILE_MODE=packed` 时, 一个组合的分块缩略图合成的单张纹理.
    packed_sheet: Option<blocks::PackedSheet>,
    pub(crate) block_bg: Option<BlockBgTile>,
    /// 放大超过缩略图密度后, 视口内的原图裁块.
    view_detail: Vec<PieceDetail>,
    detail_gen: u64,
    detail_pending: Option<Vec<lod::LodNeed>>,
    lod_cache: HashMap<PathBuf, Arc<image::RgbImage>>,
    lod_cache_order: Vec<PathBuf>,
    /// 各块在原始页图条带上预计算的谱表锚点 (相对条带顶, `None` = 非谱表).
    /// 当前页对齐用这个, 不在缩放后的预览画布上重检.
    pub(crate) piece_staff_ys: HashMap<String, Option<i32>>,
    /// 当前组合"应该"的纵向目标位置 (`natural_voff(拼合图高度) +
    /// group_voff_shift` 理想情况下应等于这个值). 拖动分块时会把当时的
    /// 居中留白折进第一块 `gap_before` (页面绝对坐标, y=0 即页顶), 并把
    /// 这个目标值置 0 (顶对齐). 只在这里记录*意图*, 具体应该写入多少
    /// `DocState::group_voff_shift` 由宿主结合真实宽高比
    /// (`apply_bg::process::natural_voff`) 精确反算. 纳入撤销/重做快照
    /// (`UndoSnapshot::voff_target`), 保证撤销后位置能精确复原.
    pub(crate) voff_target: i64,
    /// 当前选中/拖动的块 (未选中任何蒙版时才生效).
    pub(crate) block_selected: Option<String>,
    /// 鼠标当前悬停在分块的哪一区 (无拖动时按位置实时更新),
    /// 只有这时才把光标换成上下 / 左右拉伸样式, 不能整个画布都换.
    pub(crate) block_hover: Option<BlockHitZone>,
    /// 最近一次鼠标事件是否按着 Shift (悬停时光标左右 / 上下切换用;
    /// 拖动轴向在按下时锁定, 见 `DragKind::BlockMove::horizontal`).
    pub(crate) last_shift: bool,
    /// 锁定的 (img_w, img_h), 用于计算显示缩放比例, 并作为「分块贴图预览」
    /// 开关: `Some` 时画布画分块 GPU 贴图而不是可能过期的整图. 拼合图总
    /// 高会随拖动实时变化, 如果每帧都按最新尺寸重算「适应视口」缩放,
    /// 画面会跟着抖动/整体缩放, 屏幕坐标换算成图像坐标的比例也跟着变,
    /// 导致拖动手感卡顿、鼠标位移跟分块实际位移对不上 (尤其是向上拖动
    /// 需要精确吃掉间距时最明显). 拖动开始时锁定; 松手/撤重后仍保持,
    /// 直到宿主把匹配的整图回填 (`update_base_image`), 避免中间一帧闪回
    /// 拖之前的合成图.
    pub(crate) block_drag_freeze: Option<(f32, f32)>,
    /// `self.masks` 是否已是谱面坐标 (未缩放, 不含 hoff/voff).
    /// 宿主灌入的是画布坐标; 第一次套上 `preview_frame` 后转成谱面坐标,
    /// 之后缩放/平移只改变换不改数字, 避免反复 round-trip 累计误差.
    pub(crate) masks_are_sheet: bool,
    /// 当前组合的辅助线 (画布坐标系固定参考线, 仅蒙版画布内可见, 不参与
    /// 导出/合成), 随 `session_key` 一起切换.
    pub(crate) guides: GuideState,
    /// 已选中的辅助线下标 (into `self.guides.lines`).
    pub(crate) guide_selected: HashSet<usize>,
    /// 鼠标悬停的辅助线下标.
    pub(crate) guide_hover: Option<usize>,
    /// 宿主填充: 工程是否启用了底色层 (`DocState::bg_enabled`), 只用于
    /// 侧栏导出按钮的文案跟随, 不影响蒙版编辑本身的任何计算.
    pub(crate) bg_applied: bool,
    /// 左键开关是否作用到全部组合 (工程级, 宿主持久化).
    pub(crate) guides_global: bool,
    /// 同样根数的组合是否同步辅助线位置 (工程级, 宿主持久化).
    pub(crate) guides_sync: bool,
    /// 辅助线按钮右键菜单 (窗口坐标).
    pub(crate) guide_menu: Option<(f32, f32)>,
    /// 对齐按钮右键菜单 (窗口坐标).
    pub(crate) align_menu: Option<(f32, f32)>,
    /// 请宿主代办的全局辅助线/对齐操作; 宿主 observe 后 `take`.
    pub(crate) guide_host_cmd: Option<GuideHostCmd>,
    /// 宿主正在后台生成当前预览 (切组合/切面板). 画布叠「加载中…」,
    /// 像分块页那样先切过去再等像素, 不堵在界面线程上.
    pub(crate) canvas_loading: bool,
    /// 宿主「底色」预览: 只显示/平移/缩放, 不编辑蒙版或分块.
    pub(crate) preview_only: bool,
    /// 预览态普通滚轮: 宿主取出后切组合. -1 上一组, +1 下一组.
    pub(crate) preview_wheel: i32,
    /// 蒙版编辑态 Ctrl+Shift+滚轮: 宿主取出后切组合. -1 上一组, +1 下一组.
    pub(crate) page_step_wheel: i32,
    /// 宿主滴管: 从预览图取色, 不改蒙版色.
    pub(crate) host_pick_armed: bool,
    pub(crate) host_pick_hover: Option<[u8; 3]>,
    pub(crate) host_pick_click: Option<[u8; 3]>,
    /// 嵌入宿主时「导出本页」选出的路径; 宿主 `take` 后按终稿拼合写出.
    pub(crate) pending_export_path: Option<PathBuf>,
}

impl MaskToolApp {
    pub fn new(cx: &mut Context<Self>, initial: Option<PathBuf>) -> Self {
        let rgb_r_input =
            cx.new(|cx| apply_bg::text_input::TextInput::new(cx, "255", "R").with_compact(true));
        let rgb_g_input =
            cx.new(|cx| apply_bg::text_input::TextInput::new(cx, "255", "G").with_compact(true));
        let rgb_b_input =
            cx.new(|cx| apply_bg::text_input::TextInput::new(cx, "255", "B").with_compact(true));
        cx.observe(&rgb_r_input, |this, _, cx| this.apply_rgb_inputs(cx))
            .detach();
        cx.observe(&rgb_g_input, |this, _, cx| this.apply_rgb_inputs(cx))
            .detach();
        cx.observe(&rgb_b_input, |this, _, cx| this.apply_rgb_inputs(cx))
            .detach();
        let mut app = Self {
            focus_handle: cx.focus_handle(),
            image_path: None,
            page_masks: std::collections::HashMap::new(),
            rgb_image: None,
            render_image: None,
            gpu_drop: Vec::new(),
            img_w: 0,
            img_h: 0,
            masks: Vec::new(),
            selected: HashSet::new(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            histories: std::collections::HashMap::new(),
            mask_color: [255, 255, 255],
            mask_opacity: DEFAULT_MASK_OPACITY,
            brush_color: [255, 255, 255],
            brush_opacity: DEFAULT_BRUSH_OPACITY,
            recent_colors: MaskColorPrefs::default().recent_colors,
            mode: ToolMode::Select,
            zoom: 1.0,
            pan: point(0.0, 0.0),
            user_zoomed: false,
            view_bounds: Bounds::default(),
            opacity_track: Bounds::default(),
            brush_size_track: Bounds::default(),
            sb_bounds: Bounds::default(),
            hue_bounds: Bounds::default(),
            side_bounds: Bounds::default(),
            picker_layer_bounds: Bounds::default(),
            mask_swatch_bounds: Bounds::default(),
            brush_swatch_bounds: Bounds::default(),
            brush_size: BRUSH_SIZE_DEFAULT,
            color_picker_open: false,
            color_picker_target: ColorPickerTarget::Brush,
            picker_h: 0.0,
            picker_s: 0.0,
            picker_v: 1.0,
            sb_image: None,
            hue_image: None,
            rgb_r_input,
            rgb_g_input,
            rgb_b_input,
            rgb_syncing: false,
            eyedropper_armed: false,
            eyedropper_backup: None,
            poly_draft: None,
            poly_cursor: None,
            brush_cursor: None,
            opacity_undid: false,
            drag: None,
            toolbar_press: None,
            status: "就绪".into(),
            hint: format!(
                "框选/套索与画笔各有独立颜色与透明度 (点色块打开选色盘).\n橡皮单击擦顶层, 拖动擦光. {}Z/Y 撤重.",
                apply_bg::primary_mod()
            )
            .into(),
            embed_side_width: 0.0,
            session_key: None,
            prefs_dirty: false,
            block_heights: Vec::new(),
            spread: false,
            spread_mirror_x: true,
            spread_drag_pin: None,
            piece_widths: Vec::new(),
            block_layout: Vec::new(),
            block_voff: 0,
            block_hoff: 0,
            block_bg_left: 0,
            block_bg_top: 0,
            block_shows_bg: false,
            content_scale: 1.0,
            block_tiles: Vec::new(),
            device_scale: 1.0,
            packed_sheet: None,
            view_detail: Vec::new(),
            detail_gen: 0,
            detail_pending: None,
            lod_cache: HashMap::new(),
            lod_cache_order: Vec::new(),
            block_bg: None,
            piece_staff_ys: HashMap::new(),
            voff_target: 0,
            block_selected: None,
            block_hover: None,
            last_shift: false,
            block_drag_freeze: None,
            masks_are_sheet: true,
            guides: GuideState::default(),
            guide_selected: HashSet::new(),
            guide_hover: None,
            bg_applied: false,
            guides_global: false,
            guides_sync: false,
            guide_menu: None,
            align_menu: None,
            guide_host_cmd: None,
            canvas_loading: false,
            preview_only: false,
            preview_wheel: 0,
            page_step_wheel: 0,
            host_pick_armed: false,
            host_pick_hover: None,
            host_pick_click: None,
            pending_export_path: None,
        };
        app.rebuild_hue_image();
        app.rebuild_sb_image();
        if let Some(path) = initial {
            app.load_image(path, cx);
        }
        app
    }

    pub fn is_canvas_loading(&self) -> bool {
        self.canvas_loading
    }

    pub fn focus_handle_ref(&self) -> &FocusHandle {
        &self.focus_handle
    }

    /// Shift 决定分块是左右拖还是上下拖. 修饰键事件不带鼠标移动, 这里直接换光标.
    pub fn note_shift(&mut self, shift: bool, cx: &mut Context<Self>) {
        if self.last_shift == shift {
            return;
        }
        self.last_shift = shift;
        cx.notify();
    }

    pub(crate) fn retire_gpu_image(&mut self, img: Option<Arc<RenderImage>>) {
        if let Some(img) = img {
            self.gpu_drop.push(img);
        }
    }

    /// 宿主每帧取走旧贴图, 在自己的 `Window` 上 `drop_image`.
    pub fn take_gpu_drops(&mut self) -> Vec<Arc<RenderImage>> {
        std::mem::take(&mut self.gpu_drop)
    }

    /// 切走蒙版/底色面板时丢掉预览像素, 会话键与撤重栈保留.
    /// 下次 `load_layered_preview` 会再灌贴图. 大块 CPU 像素放到后台线程释放.
    pub fn drop_preview_pixels(&mut self) {
        if let Some(rgb) = self.rgb_image.take() {
            std::thread::spawn(move || drop(rgb));
        }
        self.replace_render_image(None);
        let tiles = std::mem::take(&mut self.block_tiles);
        let bg = self.block_bg.take();
        let mut cpu = Vec::new();
        for tile in &tiles {
            cpu.push(tile.thumb.clone());
        }
        if let Some(bg) = &bg {
            cpu.push(bg.thumb.clone());
        }
        self.block_tiles = tiles;
        self.block_bg = bg;
        self.set_block_tiles(Vec::new(), None);
        if !cpu.is_empty() {
            std::thread::spawn(move || drop(cpu));
        }
    }

    pub fn accounted_memory(&self) -> MaskMemory {
        let mut mem = MaskMemory::default();
        if let Some(rgb) = self.rgb_image.as_ref() {
            mem.rgb = rgb.width() as u64 * rgb.height() as u64 * 3;
        }
        mem.tile_n = self.block_tiles.len();
        for t in &self.block_tiles {
            let (w, h) = t.thumb.dimensions();
            mem.tiles_rgb += w as u64 * h as u64 * 3;
            mem.tiles_gpu += w as u64 * h as u64 * 4;
        }
        for d in &self.view_detail {
            mem.tiles_gpu += gpu_tex_bytes(&d.tex);
        }
        for img in self.lod_cache.values() {
            mem.tiles_rgb += img.width() as u64 * img.height() as u64 * 3;
        }
        if let Some(bg) = self.block_bg.as_ref() {
            let (w, h) = bg.thumb.dimensions();
            mem.bg_rgb = w as u64 * h as u64 * 3;
            mem.bg_gpu = w as u64 * h as u64 * 4;
        }
        if let Some(img) = self.render_image.as_ref() {
            mem.render_gpu = gpu_tex_bytes(img);
        }
        for img in &self.gpu_drop {
            mem.gpu_drop += gpu_tex_bytes(img);
        }
        if let Some(img) = self.sb_image.as_ref() {
            mem.picker_gpu += gpu_tex_bytes(img);
        }
        if let Some(img) = self.hue_image.as_ref() {
            mem.picker_gpu += gpu_tex_bytes(img);
        }
        mem
    }

    pub(crate) fn replace_render_image(&mut self, new: Option<Arc<RenderImage>>) {
        let old = self.render_image.take();
        self.retire_gpu_image(old);
        self.render_image = new;
    }

    pub fn set_embed_side_width(&mut self, w: f32) {
        self.embed_side_width = w;
    }

    pub fn set_preview_only(&mut self, on: bool) {
        if self.preview_only == on {
            return;
        }
        self.preview_only = on;
        if on {
            self.mode = ToolMode::Select;
            self.drag = None;
            self.selected.clear();
            self.block_selected = None;
            self.poly_draft = None;
            self.eyedropper_armed = false;
            self.host_pick_armed = false;
            self.host_pick_hover = None;
            self.host_pick_click = None;
            self.preview_wheel = 0;
            self.page_step_wheel = 0;
        }
    }

    pub fn take_preview_wheel(&mut self) -> i32 {
        let v = self.preview_wheel;
        self.preview_wheel = 0;
        v
    }

    pub fn take_page_step_wheel(&mut self) -> i32 {
        let v = self.page_step_wheel;
        self.page_step_wheel = 0;
        v
    }

    pub fn set_host_pick_armed(&mut self, on: bool, cx: &mut Context<Self>) {
        self.host_pick_armed = on;
        if !on {
            self.host_pick_hover = None;
        }
        self.host_pick_click = None;
        cx.notify();
    }

    pub fn take_host_pick_click(&mut self) -> Option<[u8; 3]> {
        self.host_pick_click.take()
    }

    pub fn take_export_path(&mut self) -> Option<PathBuf> {
        self.pending_export_path.take()
    }

    pub fn selected_masks_empty(&self) -> bool {
        self.selected.is_empty()
    }

    pub fn set_status_text(&mut self, s: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.status = s.into();
        cx.notify();
    }

    pub fn host_pick_hover(&self) -> Option<[u8; 3]> {
        self.host_pick_hover
    }

    pub fn host_pick_armed(&self) -> bool {
        self.host_pick_armed
    }

    pub fn image_path(&self) -> Option<&PathBuf> {
        self.image_path.as_ref()
    }

    /// 若路径与当前不同则载入 (嵌入宿主切页时调用).
    pub fn sync_image_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.image_path.as_ref() == Some(&path) {
            return;
        }
        self.load_image(path, cx);
    }

    pub fn opacity(&self) -> f32 {
        self.mask_opacity
    }

    pub fn set_opacity(&mut self, opacity: f32) {
        self.mask_opacity = opacity.clamp(0.05, 1.0);
        self.prefs_dirty = true;
    }

    pub fn color_prefs(&self) -> MaskColorPrefs {
        MaskColorPrefs {
            recent_colors: self.recent_colors.clone(),
            mask_opacity: self.mask_opacity,
            brush_opacity: self.brush_opacity,
            mask_color: self.mask_color,
            brush_color: self.brush_color,
        }
        .clamp()
    }

    pub fn apply_color_prefs(&mut self, prefs: MaskColorPrefs) {
        let prefs = prefs.clamp();
        self.recent_colors = prefs.recent_colors;
        self.mask_opacity = prefs.mask_opacity;
        self.brush_opacity = prefs.brush_opacity;
        self.mask_color = prefs.mask_color;
        self.brush_color = prefs.brush_color;
        self.sync_picker_hsv_from_target();
        self.rebuild_sb_image();
        self.prefs_dirty = false;
    }

    pub fn take_prefs_dirty(&mut self) -> bool {
        let d = self.prefs_dirty;
        self.prefs_dirty = false;
        d
    }
}

impl Focusable for MaskToolApp {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for MaskToolApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.drag.is_some() && !window.is_window_active() {
            self.apply_mouse_up_at(point(px(0.), px(0.)), cx);
        }
        let scale = window.scale_factor();
        if scale.is_finite() && scale > 0.05 {
            self.device_scale = scale;
        }
        for img in self.take_gpu_drops() {
            ui_kit::drop_gpu_image(window, img);
        }
        let title: SharedString = match &self.image_path {
            Some(p) => format!(
                "蒙版遮盖 — {}",
                p.file_name().and_then(|s| s.to_str()).unwrap_or("image")
            )
            .into(),
            None => "蒙版遮盖 / Mask Overlay".into(),
        };

        div()
            .id("root")
            .key_context("MaskTool")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &OpenFile, window, cx| this.open_file(window, cx)))
            .on_action(
                cx.listener(|this, _: &ExportImage, window, cx| this.export_image(window, cx)),
            )
            .on_action(cx.listener(|this, _: &FitView, _, cx| this.fit_to_view(cx)))
            .on_action(cx.listener(|this, _: &DeleteSelected, _, cx| this.delete_selected(cx)))
            .on_action(cx.listener(|this, _: &ClearMasks, _, cx| this.clear_masks(cx)))
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| this.select_all_masks(cx)))
            .on_action(cx.listener(|this, _: &ToggleDrawMode, _, cx| this.toggle_draw_mode(cx)))
            .on_action(cx.listener(|this, _: &TogglePanMode, _, cx| this.toggle_pan_mode(cx)))
            .on_action(cx.listener(|this, _: &ToggleBrushMode, _, cx| this.toggle_brush_mode(cx)))
            .on_action(cx.listener(|this, _: &TogglePolyMode, _, cx| this.toggle_poly_mode(cx)))
            .on_action(cx.listener(|this, _: &CancelPolyDraft, _, cx| this.cancel_poly_draft(cx)))
            .on_action(cx.listener(|this, _: &Undo, _, cx| this.undo(cx)))
            .on_action(cx.listener(|this, _: &Redo, _, cx| this.redo(cx)))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                if let Some(p) = first_image_in_paths(paths.paths()) {
                    this.load_image(p, cx);
                }
            }))
            .on_modifiers_changed(
                cx.listener(|this, ev: &gpui::ModifiersChangedEvent, _, cx| {
                    this.note_shift(ev.modifiers.shift, cx);
                }),
            )
            .relative()
            .capture_any_mouse_down(cx.listener(|this, ev: &MouseDownEvent, _, _| {
                if ev.button == MouseButton::Left {
                    this.clear_toolbar_press();
                }
            }))
            .capture_any_mouse_up(cx.listener(|this, ev: &MouseUpEvent, _, cx| {
                if ev.button == MouseButton::Left && this.drag.is_some() {
                    this.apply_mouse_up_at(ev.position, cx);
                }
            }))
            .flex()
            .flex_col()
            .size_full()
            .bg(ui_kit::chrome(0xf8fafc))
            .text_color(ui_kit::chrome(0x0f172a))
            .font_family(apply_bg::ui_font())
            .child(
                div()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(ui_kit::chrome(0xcbd5e1))
                    .child(
                        div()
                            .text_lg()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(self.toolbar(cx)),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_h(px(0.))
                    .child(self.image_view(cx))
                    .child(self.side_panel(cx)),
            )
    }
}

pub fn run_gui(initial: Option<PathBuf>) {
    gpui::application().run(move |cx: &mut App| {
        ui_kit::load_prefs_from_disk();
        cx.bind_keys([
            KeyBinding::new("e", ExportImage, Some("MaskTool")),
            KeyBinding::new("f", FitView, Some("MaskTool")),
            KeyBinding::new("delete", DeleteSelected, Some("MaskTool")),
            KeyBinding::new("backspace", DeleteSelected, Some("MaskTool")),
            KeyBinding::new("b", ToggleDrawMode, Some("MaskTool")),
            KeyBinding::new("l", TogglePolyMode, Some("MaskTool")),
            KeyBinding::new("p", TogglePanMode, Some("MaskTool")),
            KeyBinding::new("escape", CancelPolyDraft, Some("MaskTool")),
        ]);
        cx.bind_keys(apply_bg::bind_primary("o", OpenFile, Some("MaskTool")));
        cx.bind_keys(apply_bg::bind_primary("a", SelectAll, Some("MaskTool")));
        cx.bind_keys(apply_bg::bind_primary("z", Undo, Some("MaskTool")));
        cx.bind_keys(apply_bg::bind_primary("y", Redo, Some("MaskTool")));
        cx.bind_keys(apply_bg::bind_primary("shift-z", Redo, Some("MaskTool")));
        let bounds = Bounds::centered(None, size(px(1200.), px(860.)), cx);
        let initial = initial.clone();
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some("蒙版遮盖 / Mask Overlay".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |window, cx| {
                cx.new(|cx| {
                    let app = MaskToolApp::new(cx, initial.clone());
                    app.focus_handle.focus(window, cx);
                    app
                })
            },
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
