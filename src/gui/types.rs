//! GUI 内部类型、常量和帮助文案.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use crate::model::{Group, Page, Region};
use gpui::{Pixels, Point, SharedString};
use mask_tool::guide::GuideState;
use mask_tool::layout::BlockAdjust;
use mask_tool::mask::MaskRect;

pub(crate) const CROP_HISTORY_LIMIT: usize = 64;

pub(crate) const A4_RATIO: f32 = 210.0 / 297.0;
pub(crate) const SIDE_PANEL_W: f32 = 340.0;
/// 左右工作区之间的分隔条宽度.
pub(crate) const SIDE_SPLIT_W: f32 = 5.0;
pub(crate) const SIDE_PANEL_MIN: f32 = 220.0;
/// 拖拽排序: 超过此像素位移才进入拖拽态 (防点击抖动出虚影)
pub(crate) const REORDER_DRAG_SLOP: f32 = 5.0;
pub(crate) const SIDE_PANEL_MAX: f32 = 720.0;
/// 页数超过此值时页签只渲染可视范围 (文案仍是页码:文件名).
pub(crate) const TAB_VIRTUAL_THRESHOLD: usize = 48;
/// 页签估宽 (页码:文件名 + 间距); 有实测后用平均值.
pub(crate) const TAB_SLOT_PX: f32 = 76.0;
/// 「组织页面」缩略图最长边 (像素).
pub(crate) const ORG_THUMB_MAX_SIDE: u32 = crate::page_cache::ORG_THUMB_SIDE;
pub(crate) const ORG_CELL_W: f32 = 128.0;
pub(crate) const ORG_THUMB_W: f32 = 112.0;
pub(crate) const ORG_THUMB_H: f32 = 158.0;
pub(crate) const ORG_GRID_GAP: f32 = 12.0;
/// 对开一册: 左右两页贴在书脊两侧. 一行能放几册按这个宽度算, 再摊满面板.
pub(crate) const SPREAD_PAGE_W: f32 = 148.0;
pub(crate) const SPREAD_THUMB_W: f32 = 136.0;
pub(crate) const SPREAD_THUMB_H: f32 = 176.0;
pub(crate) const SPREAD_SPINE_W: f32 = 10.0;
pub(crate) const SPREAD_BOOK_PAD: f32 = 8.0;
pub(crate) const SPREAD_BOOK_BORDER: f32 = 1.0;
pub(crate) const SPREAD_BOOK_W: f32 =
    SPREAD_BOOK_PAD * 2.0 + SPREAD_BOOK_BORDER * 2.0 + SPREAD_PAGE_W * 2.0 + SPREAD_SPINE_W;
pub(crate) const SPREAD_BOOK_GAP: f32 = 20.0;
/// 对开滚动区四周留白. 用像素而不是 `p_4`, 好和下面的可用宽度用同一个数.
pub(crate) const SPREAD_SCROLL_PAD: f32 = 16.0;
pub(crate) const ORG_SCROLLBAR_W: f32 = 10.0;
/// 组织页面 overlay 相对窗口的边距 (原先 p_4 = 1rem).
pub(crate) const ORG_SLOT_PAD: f32 = 16.0;
/// 组织页面卡片水平 chrome: 左右 padding + border_1.
pub(crate) const ORG_CARD_PAD_X: f32 = 16.0;
pub(crate) const ORG_CARD_BORDER: f32 = 1.0;
pub(crate) const ORG_CARD_CHROME_X: f32 = ORG_CARD_PAD_X * 2.0 + ORG_CARD_BORDER * 2.0;
/// 页签中间 PDF 名的最大显示列宽 (半角=1, 全角=2). 超出则截断并加…….
pub(crate) const TAB_LABEL_NAME_COLS: usize = 11;
/// 输出组合 / 蒙版组合超过此值时只渲染可视范围 (数据仍是全部).
pub(crate) const GROUP_LIST_VIRTUAL_THRESHOLD: usize = 80;
pub(crate) const GROUP_ROW_PX: f32 = 30.0;
pub(crate) const MASK_TAB_SLOT_PX: f32 = 96.0;
/// 「组合分块」列表每行估高.
pub(crate) const MASK_BLOCK_ROW_PX: f32 = 28.0;
pub(crate) const HELP_TEMPLATE: &str = "\
【分块】快捷键:\n\
  {m}O 打开图片/PDF (仅本面板) | {ms}N 新建工程 | {ms}O 打开工程 | {m}S 保存工程 | {ms}S 另存工程\n\
  D 识别本页 | A 识别全部页\n\
  设置里的项目属性切换「谱表分块」或「双页对开」. 对开不识别谱表, 按页序两页一册 (末页落单则右页留空, 要错开就在前面插入空白页). 空白页是和这格空页一样的占位, 不是白纸, 成片里不画它. 一对里左右都是空页时, 这一对自动去掉. 缩略图下是这一页自己的文件名, `_p` 页码始终留着, 太长时省略号放在页码前面. 拖动换位后仍然认得出来. 多册按左侧面板宽度折行: 按原册宽算一行放得下几册, 再把这一行的宽度摊满, 长宽比不变. 拖动改页序, 拖到相邻页且不会换位时不亮指示线; 把一对的右页拖进下一对左页的左侧, 会在原位置补空白页, 让左页单独留下. {m}点击按点选顺序多选, Shift 连选, Delete 删除. 悬停两页之间出现竖线, 点一下选中这一节; 一对页面中间的书脊一直显示, 也可以点选. 选中节后, 「复制」和粘贴把选中页收成一串, 插在这两页中间. 没选节时仍紧贴在最后点中的那一页右侧 (中间有空的也会靠拢). {m}C 只记入待贴内容, {m}V 贴到选中的节, 否则贴到当时选中页的右侧. 右键可复制, 粘贴到这一页的左侧或右侧, 或在这一页前面或后面插入空白页. 点一册后切到蒙版即这一对开.\n\
  对开的蒙版可直接拖页面 (不必按 Shift). 左右可以从初始位置向外滑出成片, 直到这一页只剩一条边还留在原来的成片里; 往对面拖则停在成片对侧. 上下和谱表分块一样, 到边就停: 两页一样高时已经顶住上下边, 不能再上下拖. 「左右对称」默认开着: 拖一页, 另一页反向移动. 关掉后只移动被拖的那一页, 另一页留在原地. 「同步左右」把当前这一对里各页相对自己槽位的左右偏移, 按像素套到其余每一对的同一侧 (左对左, 右对右). 页更窄、移不到那么远时停在成片边缘, 已画上的蒙版跟着页走. 只改左右, 不改上下和四边裁切. 当前只有左页时, 只同步各对的左页. 四边仍是裁切, 向外扩也留在成片里. 此模式没有辅助线和对齐. 谱表分块仍是 Shift+拖左右, 探出原块左右的部分只在蒙版里画出, 终稿会裁掉.\n\
  N 添加新块 | S 分割块 | M 合并组合 | {m}M 一键两两合并 | U 拆开组合 | G 共享脚注 | Delete 删除\n\
  E 导出组合 | R 重置本页分组 | P 组织页面 | H / F1 操作说明\n\
  {m}A 全选本页原子块 | 输出组合 {m}点击多选 (拖拽时整块一起调序)\n\
  {m}Z/Y 撤重 (按当前标签页独立记忆; 关闭页面亦可撤回)\n\
  滚轮上下平移画布, Shift+滚轮左右平移, {m}滚轮缩放\n\
  {m}← / {m}↑ 上一页, {m}→ / {m}↓ 下一页; {ms}滚轮同样 (向上上一页, 向下下一页, 到头即停)\n\
\n\
【底色】 (右侧切到底色后):\n\
  左侧预览底色与组合 (不可编辑, 滚轮切换组合);\n\
  右侧「选择底色」导入图片. 「应用底色」/「取消底色」与「使用纯色底色」/「取消纯色底色」互斥;\n\
  「底色修图」编辑导入的底色图. 「设为分辨率」把目标分辨率设为导入原图的宽高, 不是裁进页面或等比填充之后的尺寸. 「等比填充」按目标分辨率等比放大底色, 短边对齐. 长边超出不超过 10 像素和目标边的 0.5% (取较宽者) 时改为与目标相同; 超出更多则保留长边. 长边保留时, 修图中的画布和选区吸附到居中的目标分辨率边界, 之后的修图使用这张图. 谱面按蒙版的同一规则贴到这一页: 宽度对齐目标分辨率, 整段留在画面内, 更高时才缩小以装入页高. 修图右侧为「工具 / 滤镜 / 调整」. 滤镜中灰度, 棕褐, 锐化, 模糊, 褪色, 暗角用拖动条加深 (0 为原图, 向右更强), 自动色阶和反相为单次应用. 调整用拖动条改亮度, 对比度, 饱和度, 色温, 色调, 高光和阴影 (0 为原图, 可正负调节). 底色已应用时写回底色; 未应用时更新底色图, 再点「应用底色」;\n\
  选择底色按文件内容识别格式. 扩展名写成 .png 的 JPEG 也使用真实宽高. 小于目标分辨率的图, 「应用底色」按「等比填充」的同一规则等比放大后再裁入页面.\n\
  取消底色后, 矢量谱按墨色垫色 (白墨垫深色, 黑墨垫白), 透明处不再垫白.\n\
  调色盘提供 HSV / RGB / 最近色. 滴管可从左侧预览取谱纸色;\n\
  目标分辨率与批量加底色相互独立. {m}Z/Y 可撤回应用, 取消, 等比填充, 设为分辨率, 纯色和目标分辨率\n\
\n\
【蒙版】快捷键 (右侧切到蒙版后):\n\
   初始为选择态 (不激活框选); 未选中任何蒙版时可直接拖动/拉伸「组合分块」 (拖上下移; 拖左右边裁宽; Shift+拖左右移, 可超出原块左右; 拖动中贴图跟手)\n\
  B 框选 | L 套索 (单击折线, 按住拖轨迹, 靠近首点点击或拖回起点闭环) | P 平移 | 画笔/橡皮 (侧栏, 可调色/粗细; {a}+滚轮调大小)\n\
  E 导出本页图片 | F 适应 | Delete 删除选中\n\
  {m}← / {m}↑ 上一组合, {m}→ / {m}↓ 下一组合; {ms}滚轮同样 (向上上一组合, 向下下一组合, 到头即停)\n\
  {m}A 全选蒙版 | {m}Z/Y 撤重 (蒙版与分块微调共用, 按组合独立记忆, 切走再回来仍可撤)\n\
  右侧「组合分块」里「修图 (T)」或按 T: 对选中分块进入修图. 矢量页打开矢量修图, 位图页打开位图修图\n\
  框选 (V) / 魔棒 (W) / 套索 (L) 拖边界改选区 (吸附画布边/起点), 提出图层 (J); 移动 (M) 拖图层 (Shift 锁横平竖直), 拖边角拉伸 (Shift 锁比例), 再往外拖旋转 (Shift 按 15° 吸附); 画布 (K) 拖边吸附原尺寸与图层边界;\n\
  图章 (S) 按住 {a} 取样; 画笔 (B) 点色块开调色盘, {a} 点画布取色; 橡皮 (E) 痕迹 (笔尖/整笔) 或图层, 单击只动最上层, 拖动擦碰到的; 画笔/修复/图章/橡皮 {a}+滚轮调大小; 魔棒按 Photoshop 容差选当前图层的真实像素 (连续/抗锯齿可关; Shift 加选, {a} 减选, Shift+{a} 交选); 图层可拖动调叠放顺序;\n\
  画笔调色盘可调不透明度, 滴管连透明度一起取. 点在画布上时 {m}C / {m}V 复制粘贴选区; 点在图层面板上时复制粘贴图层. 图层行带缩略图;\n\
  右侧是「工具 / 滤镜 / 调整」, 可以来回切换, 不清除选区. 画笔, 橡皮, 修复, 图章, 魔棒会打开工具页; 框选, 移动, 画布, 套索不切换. 滤镜和调整对当前图层生效, 有选区时只改选区. 滤镜里可加深的几项和调整一样用拖动条, 0 为原图. 灰度和棕褐在右端达到上限; 锐化, 模糊, 褪色, 暗角的右端强于单次应用. 自动色阶与反相为单次应用. 调整向右增强, 向左减弱; 色温向右偏暖, 色调向右偏品红;\n\
  橡皮可擦痕迹 (笔尖或整笔) 或图层: 单击只动最上层, 拖动擦碰到的. 魔棒: Shift 加选, {a} 减选, Shift+{a} 交选. 套索: 单击折线, 按住拖轨迹, 靠近首点或松手闭环;\n\
  Esc: 先关闭取色, 调色盘或未闭合的套索; 有选区则取消选区 ({m}Z 恢复, {m}Y 再取消); 没有这些时离开修图. 有未应用的改动时询问是否应用. 不切回框选;\n\
  应用并退出=写下这块覆盖; 还原=这块回到初始裁切, 仍留在修图\n\
  {m}S 保存工程 (修图里也是保存, 不是应用). 分块改了这条的上下沿后, 拼合和导出改用当前裁切, 修图文件留着, 列表标「脱离」; 改回原范围后自动重新套用. 蒙版里再拖边不取消修图.\n\
  修图改变条带高度时, 完全在这块下方的遮盖跟着平移; 压在这块上的遮盖留在原位置.\n\
  矢量修图 (矢量页按 T, 此页里 H 是手形, 操作说明用 F1 或标题栏 ?):\n\
  选择 (V) 点选或框选完全包住的元素. 点组合先选整组, 再点一次选里面的元素. Shift 追加, {m}切换, {a} 拖动复制, {m}A 全选看得见的元素. 拖动移动 (Shift 锁横平竖直), 方向键微调 (Shift 一步为 10), 拖边角拉伸 (Shift 锁比例), 再往外拖旋转 (Shift 按 15° 吸附);\n\
  节点 (A) 拖锚点, 双击在平滑和尖角之间切换, Delete 删点, 点另一条路径可切换; 画布 (K) 拖四边改大小; 手形 (H 或按住空格) 平移, 滚轮平移, {m}滚轮缩放;\n\
  钢笔 (P) 单击加点, 拖出手柄, 靠近起点吸附并闭合, Enter 结束, Esc 放弃这一笔; 铅笔 (B) 按住描绘, {a}+滚轮改粗细, {a} 单击吸取外观; 橡皮 (E) 对准一个元素, 按下就删掉这一个; 套索 (L) 圈住完全包在里面的元素, Shift 追加, {m}切换, {a} 去掉;\n\
  {m}G 组合, {ms}G 取消组合, {ma}G 重新组合; {m}C / {m}V 复制粘贴 (点在画布上是对象, 点在图层面板上是图层); J 取出到新图层; F2 重命名; F 适应; 右键菜单有同样这些项. Delete 删除选中;\n\
  外观: 左键色块打开调色盘 (HSV / RGB / 不透明度 / 最近色), 右键在有颜色和无之间切换, 填充和描边可对调; {a}+滚轮调线宽. 点中对象后色块改成它现在的填充和描边. 侧栏「导入其它块」把同组合的其它矢量块收成新图层. 图层可隐藏, 拖动排序, 并带缩略图;\n\
  Esc: 先关菜单, 重命名, 调色盘, 未完成的钢笔或套索; 有选中则取消选中; 没有这些时离开修图. 有未应用的改动时询问是否应用. 应用写下矢量场景; 还原回到进入时的谱面. {m}S 仍是保存工程. 拼合和导出按当次分辨率光栅这张场景, 不读 flat.png. 分块改了上下沿后同样标「脱离」, 改回原范围后重新套用;\n\
  顶栏「辅助线」开关 (右键: 全局开启 / 同步同根数位置 / 当前页根数);\n\
  「对齐」把本组合锚到辅助线 (右键: 全局对齐 / 还原初始状态)\n\
  有选中时透明度滑条改选中项; 无选中时改后续新建默认透明度\n\
  点击色块打开浮动取色器: HSV / 最近色 / RGB 手输; 滴管可从左侧图取色\n\
  (悬浮实时预览色盘与 RGB, 单击确认, Esc/右键取消); 画笔光标为圆形预览\n\
\n\
【视频】快捷键 (右侧切到视频后, 先在轨道/预览区点一下获得焦点):\n\
  空格 播放/暂停 | ← / → 快退/快进 1 秒 | Shift+← / Shift+→ 快退/快进 5 秒\n\
  N 在播放头插入下一张组合 (按素材池顺序自动顺延) | W 刷入下一张 | X 交叠下一张\n\
  特效轨道没有选区时, W/X 在播放头切页并附 1 秒转场; 有选区时从选区开头切页, 效果持续到选区结束, 播放头不动\n\
  I 标记淡入 | O 标记淡出\n\
  Delete / Backspace 删除当前选中的视频片段/淡入淡出/音频片段\n\
  {m}Z/Y 撤重 (时间轴操作)\n\
  鼠标: 拖动片段两端裁剪, 拖动片段整体移动; 淡入淡出轨道可直接拖选一段生成区间,\n\
  {m}点击可多选淡入淡出; 右键「保持背景为底色」只淡乐谱、不淡到黑 (多选则一起应用),\n\
  开启后色块变浅并标「·底」; 刷入和交叠钉在翻页边界, 只能拖右边缘改时长或拖页面边界一起移动,\n\
  不能叠在淡入淡出上; 视频/淡入淡出/音频边界彼此靠近时自动吸附; 时间轴总长对齐最短的非空音/视频轨\n\
  (删短一轨时较长轨一并裁齐); 末段右边缘对齐音频末尾, 向右拖会缩短该块;\n\
  音频片段可左右拖动重新排序;\n\
  播放条可选预览倍速 (x1 / x1.25 / x1.5 / x2 / x3, ffmpeg atempo 保音调, 不影响导出);\n\
  轨道区 {m}滚轮缩放、普通滚轮左右平移,\n\
  底部横条可整体拖动平移, 拖两端圆点改变缩放.\n\
\n\
操作步骤:\n\
1. 打开/拖入图片或 PDF → 多标签页; 页图写入会话临时目录, 内存只留按视口缩小的预览代理 (默认当前页±4, 高清页自动收到 ±2/±1; 输出组合/蒙版页签仍列出全部); 放大超过预览密度时再按窗口裁切原图.\n\
2. {m}S 保存为单个 .staffcrop 工程包 (zip), 下次可用 {ms}O 继续; {ms}N 新建空白工程后再导入; 有未保存改动关窗会确认.\n\
3. 标签右键菜单「复制本页」可再放一页副本; 新页的输出组合插在原页组合之后、下一页之前.\n\
   「组织页面」(P) 用缩略图网格排序/删除, 比拖页签轻松; 无叉号, {m}点击按点选顺序多选 / Shift 连选, Delete 删选中, {m}Z/Y 撤重. 悬停两页之间出现竖线, 点一下选中这一节. 选中节后, 「复制」和粘贴把选中页收成一串, 插在这两页中间. 没选节时仍紧贴在最后点中的那一页右侧. {m}C 只记入待贴内容, {m}V 贴到选中的节, 否则贴到当时选中页的右侧. 右键可复制, 或粘贴到这一页的左侧或右侧.\n\
4. 每页独立识别分块; 「识别全部页」按可用内存限并发异步处理.\n\
   识别先找五线谱表, 再看相邻谱表是否有墨迹像素直接 8 连通 (贴边分量、无内部孔洞或过窄的连通域不计).\n\
   矢量 PDF 不先光栅整页, 按长水平谱线收谱行; 没有这种谱线则收成整页一块.\n\
   设置 → 项目属性「谱行合并」在上面这一步之后再生效. 行数 1 仍是一行一块.\n\
   「页内成块」把同一页每 N 行收成一块 (上界取第一行, 下界取最后一行, 中间空隙算进去; 本页剩下的不跨页).\n\
   「跨页组合」按顺序把谱行收成组合, 页末不够就接到后面页的谱行. 标题和脚注不参与.\n\
5. 「添加新块」(N): 按下定一条边; 先上移则该边为下边线, 先下移则该边为上边线, 拖出另一边后松开.\n\
   新块按上边线 y 插入「输出组合」(本页自上而下), 不会丢到列表末尾.\n\
6. 「分割块」(S): 在已有块内点击, 于指针 y 切成上下两块.\n\
7. {m}多选可跨页, 「合并组合」(M); 脚注可用「共享脚注」让同一块出现在多组导出中.\n\
   {m}M 一键两两合并: 把本页尚未组合的块按上下顺序两两配对; 若剩一块, 则与下一页\n\
   第一块未组合块配对 (例如两页各 5 块, 在第一页按一次得到 p1c1+p1c2, p1c3+p1c4, p1c5+p2c1;\n\
   再到第二页按一次得到 p2c2+p2c3, p2c4+p2c5). 工具栏无此按钮.\n\
8. 「输出组合」可 {m}点击多选并以整块拖拽调序 (导出按列表顺序); 标签为「排序号. p页c页内」\n\
   (p/c 按该组最上块所在页及该页内自上而下序号; 未手动调序时亦按最上块自动排).\n\
   左侧点选块或切回分块时, 列表会滚到对应组合.\n\
9. 「蒙版」编辑当前组合的竖向拼合图; 组合标签与分块一致为「排序号. 来源号」\n\
   (共享脚注可在不同组画不同遮盖). 标签栏/侧栏切换组合; 与分块互相切换时会定位并滚动到对应组合.\n\
   未选中蒙版时: 拖块本体上下移动, Shift+拖左右移 (可超出原块左右, 蒙版界面仍画出并在原边界示意; 底色/视频/导出按原块左右截掉),
   拖上下边或左右边裁切/扩展 (上下先消耗块间空白, 到页顶/页底即停; 左右向内裁掉的空位用谱纸色填, 向外超出仍按原块左右截掉; 拖动中用分块贴图跟手).\n\
   预览分三层 (底色 / 组合 / 画迹), 用缩略图贴图, 导出时才按终稿拼合.\n\
   「辅助线」按五线谱块数铺线 (两端距顶 5/17、距底 4/15, 拖动按比例联动, 非镜像);\n\
   默认识别为谱表的块才占线, 文字/脚注需在菜单里加根数才纳入对齐.\n\
   一块一个谱行组时用大括号尖 (不够到顶/底谱表则用该组重心); 一块多个谱行组时\n\
   用整块几何中心 (第一组顶线到末组底线的中点); 文字用上下边界中线.\n\
   「对齐」优先保持页宽; 对不齐则改按页高缩尺 (显示变窄). 「还原初始状态」清掉微调.\n\
   「全局开启」后左键开关作用于全部组合; 「同步同根数位置」把当前页线按高度比例映到同样根数的页;\n\
   「全局对齐」后台把已铺线的组合都对齐 (与当页「对齐」同一套几何, 按原始条带算锚点).\n\
10. 「导出组合」按「输出组合」列表顺序拼接并套用各组蒙版; 蒙版侧「导出本页图片」只导出当前组合.\n\
11. 「底色」右侧面板把底色作为可撤销的底层叠加到各输出组合 (不卡界面),\n\
    「取消底色」还原为两层状态; 也可指定纯色 (与图片底色互斥); 蒙版/视频里的预览会实时带上这层底色.\n\
    「批量加底色」弹窗仍可对目录里的谱面图做独立批处理 (比例与工程目标分辨率分开).\n\
    工程页面就是目标分辨率. 谱面宽对齐这一页, 整段留在画面里, 更高时才缩小装进页高.\n\
    批量加底色: 高度足够时按谱面宽度, 上下补边; 高度不足时按谱面高度, 左右补边.\n\
12. 「视频」页: 上方预览窗 (悬浮显示可拖动的进度条; 素材按自身比例装进 16:9, 竖图不拉扁),\n\
    下方视频/淡入淡出/音频三条轨道;\n\
    右侧素材池按「输出组合」顺序显示, 点击展开该组合的预览, 拖到视频轨道指定位置即可插入;\n\
    「导入音频」可一次导入多段按顺序播放的音频 (wav/mp3/flac/ogg/m4a/aac, 如各乐章分轨); 「分割音频」按下后,\n\
    在音频轨道上点一下鼠标即可把该处的音频从此切开成两段 (命名为 原名-1 / 原名-2).\n\
    音频不打进工程 (文件往往很大), 只记原路径与切割点; 文件搬走后谱面切片和淡入淡出仍在,\n\
    预览没声、导出在合成音频时失败. 放回原路径即可恢复 (切开状态也还在); 路径变了则先删\n\
    音频轨上的旧片段再导入, 不要叠在旧片段后面 (否则总长变长, 末张谱会被拉齐).\n\
    淡入淡出可 {m}点击多选, 右键「保持背景为底色」则只淡乐谱内容、不淡到黑.\n\
13. 「导出视频」弹窗: 容器选 MP4 (音频有损 AAC, 兼容性好) 或 MKV (音频无损 FLAC);\n\
    帧率可直接点击数字修改; 画质 CRF 数值越小越清晰、文件越大; 分辨率跟随素材中最大的一张\n\
    (加底色后比例相同, 高矮谱面像素可能不同), 无需选择. 导出进度/日志直接显示在弹窗内, 不会另外弹出终端窗口.\n\
\n\
其他:\n\
  空白双击或 F 适应窗口; 拖动画布与侧栏之间的分隔条可调宽度.\n\
  P 组织页面: 缩略图后台并行加载 (关窗仍保留), 拖动排序, {m}点击按点选顺序多选 / Shift 连选, 悬停页间可选节, Delete 删除选中页, {m}C / {m}V 复制粘贴, 右键可贴到左右.\n\
  右侧顶栏可切换「分块 / 底色 / 蒙版 / 视频」四个面板.\n\
  标题栏右侧图标: 新建 / 打开工程 / 保存 / 另存 / 操作说明 / 设置 ({ms}N / {ms}O / {m}S / {ms}S / H / {m},), 悬停显示名称.\n\
  标题栏未保存改动显示 *; 异步保存中改为转圈提示.\n\
  {ms}M 把当前内存分项写到状态栏与 %TEMP%/score_sync_trace.log (页图/底色/贴图/蒙版/视频池); `SCORE_SYNC_TRACE=1` 时每 2 秒自动采样.\n\
  视频终稿缓存在工程旁 `.staffcrop.cache/pool/` (不打进 zip); 切到视频面板时按当前组合重建, 已删除组合的旧文件会清掉.\n\
  设置里可以改配色, 语言和快捷键. 若开着「启动时检查更新」且已联网, 会检查 GitHub, 有新版本则弹出当前到最新之间的版本摘要. 用 MSI 或 DMG 安装的可以直接更新并重新打开; 解压的压缩包仍打开下载页. 键位以设置为准, 下面列出的是默认方案.\n\
  PDF: 以路径和文字为主的页保持矢量 (工程里嵌 PDF, 分块坐标是 point, 不落整页 PNG). 放大时按视口重光栅. 成片在没有底色时大约按页宽 1600px, 有底色时对齐目标分辨率. 铺满扫描图、几乎没有路径的页仍走分辨率框 (默认标记尺寸×3; 页内图像更大则按图像像素预填), 导出使用导入后的像素, 不会再放大.\n\
  PDF 导入依赖 pdfium、视频导出依赖 ffmpeg, 需把对应文件放在程序所在目录 (或系统 PATH) 下.";

pub(crate) fn help_text() -> String {
    let template = if ui_kit::language() == ui_kit::Language::En {
        HELP_TEMPLATE_EN
    } else {
        HELP_TEMPLATE
    };
    // {ma} / {ms} 必须先于 {m}, 否则会被拆开.
    template
        .replace("{ms}", apply_bg::primary_shift())
        .replace("{ma}", apply_bg::primary_alt())
        .replace("{m}", apply_bg::primary_mod())
        .replace("{a}", apply_bg::alt_mod())
}

const HELP_TEMPLATE_EN: &str = "\
[Blocks]\n\
  {m}O open image/PDF (this panel only) | {ms}N new project | {ms}O open project | {m}S save | {ms}S save as\n\
  D detect this page | A detect all pages\n\
  Project properties in Settings switches Staff blocks or Two-page spread. Spread does not detect staves: pages are paired in order (a leftover last page leaves the right side empty; insert a blank page in front to offset the pairing). A blank page is an empty slot, not paper, and is not drawn in the finished image. A pair of two blanks is dropped. The filename sits under each thumbnail; the _p number is kept, with the ellipsis before the number when the name is long. Dragging to reorder keeps the name. Books wrap to the left panel width: a row that fits N books at the original size stretches those books to fill the panel, keeping the aspect ratio. Dragging onto a neighbor that would not change order shows no indicator. Dragging a right page to the left of the next pair's left page inserts a blank so the left page stays alone. {m}click adds to the selection in click order, Shift extends, Delete removes. Hovering between two pages shows a vertical line; click it to select that joint. The spine between a pair stays visible and can be selected too. With a joint selected, duplicate and paste insert between those pages. Otherwise duplicate still sits just to the right of the last clicked page. {m}C remembers the selection, {m}V pastes into the selected joint, or to the right of the selected page. Right-click can duplicate, paste to the left or right, or insert a blank before or after. Opening Mask on a book edits that pair.\n\
  Spread mask: drag a page directly (no Shift). Left and right can slide outward until one edge remains inside the original sheet; dragging toward the other page stops at the far side. Up and down stop at the edge. Mirror left/right is on by default: the other page moves the opposite way. Turn it off to move only the dragged page. Sync left/right copies the current pair's horizontal offsets, in pixels, onto the same side of every other pair. A narrower page stops at the sheet edge, and masks move with the page. Only horizontal offsets change. Edge drags stay inside the sheet. This mode has no guides or align. Staff blocks still use Shift to drag sideways; the part past the original block is drawn here and cropped in the final image.\n\
  N add block | S split | M merge | {m}M pair ungrouped | U ungroup | G share footnote | Delete delete\n\
  E export groups | R reset this page | P organize pages | H / F1 help\n\
  {m}A select all blocks on the page | {m}click multi-selects output groups\n\
  {m}Z/Y undo (remembered per panel; closing a page can still undo)\n\
  Wheel scrolls vertically, Shift+wheel horizontally, {m}wheel zooms\n\
  {m}Left / {m}Up previous page, {m}Right / {m}Down next page; {ms}wheel does the same\n\
\n\
[Background] (after switching the right side to Background):\n\
  The left side previews the background and group (read-only, wheel changes group).\n\
  Choose background imports a picture. Apply / Clear background and solid color are mutually exclusive.\n\
  Edit background opens the imported picture. Use as resolution sets the target to the source width and height. Cover scales the picture so the short side matches; a long side within 10 px and 0.5% of the target is snapped. The score uses the same placement as the mask: width matches the target, and it shrinks only when it is too tall.\n\
  Formats are detected from file contents. A picture smaller than the target is scaled with Cover when applied.\n\
  After clearing the background, vector ink is padded by its own color and transparency is no longer filled white.\n\
  The palette is HSV / RGB / recent colors. The eyedropper samples the preview.\n\
  Target resolution and batch background are independent. {m}Z/Y undoes apply, clear, cover, resolution, solid color, and target size.\n\
\n\
[Mask] (after switching the right side to Mask):\n\
  Start in select mode. With no mask selected, drag a block up/down, drag a side to crop, Shift+drag to move sideways.\n\
  B box | L lasso | P pan | brush/eraser in the sidebar ({a}+wheel changes size)\n\
  E export this page | F fit | Delete delete selection\n\
  {m}Left / Up previous group, {m}Right / Down next group; {ms}wheel does the same\n\
  {m}A select all masks | {m}Z/Y undo\n\
  T or Edit enters edit for the selected block. Vector pages open vector edit; bitmap pages open bitmap edit.\n\
  Box (V) / wand (W) / lasso (L); move (M); canvas (K). Stamp (S) samples with {a}. Brush (B). Eraser (E). {m}C / {m}V copies a selection on the canvas, or a layer when the click is on the layer panel.\n\
  Filters and Adjust affect the current layer, or the selection when there is one. Esc closes the picker or an open lasso first, then clears the selection, then leaves edit. {m}S still saves the project.\n\
  Vector edit (T on a vector page; H is the hand here, help is F1 or the title-bar ?):\n\
  Select (V), nodes (A), canvas (K), hand (H or hold Space), pen (P), pencil (B), eraser (E), lasso (L).\n\
  {m}G group, {ms}G ungroup, {ma}G regroup. {m}C / {m}V copy and paste. J extracts to a new layer. F2 renames. F fits.\n\
  Guides and Align are in the top bar. Right-click for global options.\n\
\n\
[Video] (after switching the right side to Video, click the timeline or preview first):\n\
  Space play/pause | Left / Right seek 1 second | Shift+Left / Shift+Right seek 5 seconds\n\
  N insert the next group | W wipe in the next page | X crossfade the next page\n\
  With no effect-track range, W/X cut at the playhead for 1 second. With a range, they cut at its start and run until its end, and the playhead stays put\n\
  I mark fade in | O mark fade out\n\
  Delete / Backspace deletes the selection\n\
  {m}Z/Y undo timeline edits\n\
  Drag clip edges to trim, drag the body to move. {m}click multi-selects fades. Right-click Keep background fades the score only.\n\
  {m}wheel zooms the timeline.\n\
\n\
Steps:\n\
1. Open or drop images or a PDF. Page images live in a session temp directory; memory keeps a preview proxy.\n\
2. {m}S saves one .staffcrop package. {ms}O continues later. {ms}N starts empty. Closing with unsaved changes asks first.\n\
3. Right-click a tab to duplicate the page. Organize pages (P) reorders and deletes with thumbnails. {m}click selects in click order, Shift extends, Delete removes. Hovering between two thumbnails shows a vertical line; click it to select that joint. With a joint selected, duplicate and paste insert between those pages. Otherwise duplicate sits just to the right of the last clicked page. {m}C copies, {m}V pastes into the selected joint, or to the right of the selection. Right-click can duplicate, or paste to the left or right.\n\
4. Each page is detected on its own. Detect all pages runs in parallel within the memory budget. Vector PDFs stay vector and use long horizontal staff lines.\n\
   Settings, Project, Staff packing runs after that. 1 keeps one staff line per block.\n\
   Within page joins every N lines on the same page (top of the first through bottom of the last, including the gap; a short tail stays on that page).\n\
   Across pages groups staff lines in order and continues a short tail onto the next page. Titles and footnotes stay out.\n\
5. Add block (N), split (S), merge (M), share footnote, and {m}M to pair ungrouped blocks.\n\
6. Mask edits the vertical composite of the current group. Drag blocks, then export.\n\
7. Background is an undoable layer under each output group. Batch background is separate from the project resolution.\n\
8. Video: preview, three tracks, and a pool of output groups. Audio is not stored in the project, only its path.\n\
9. Export video: MP4 (AAC) or MKV (FLAC). Resolution follows the largest still.\n\
\n\
Other:\n\
  Double-click empty space or press F to fit. Drag the splitter to resize the side panel.\n\
  The right side switches Blocks / Background / Mask / Video.\n\
  Title-bar icons: new, open, save, save as, help, settings. A * means unsaved; a spinner means saving or opening a project.\n\
  Shortcuts can be changed in Settings. The keys above are the defaults.\n\
  If Check for updates on startup is on and the machine is online, GitHub is checked once. An MSI or DMG install can update from that window and reopen; a zip build opens the download page.\n\
  PDF and video export need pdfium and ffmpeg beside the program or on PATH.\n\
";

/// 画布编辑工具 (互斥)
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum CanvasTool {
    #[default]
    Normal,
    /// 拖出新块: 首按下为锚定边, 先上/下决定上下边
    AddBlock,
    /// 在已有块内切开
    SplitBlock,
}

/// 添加新块时, 首条线扮演的角色
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum AddAnchorRole {
    /// 首线为上边线, 向下拖出下边
    Top,
    /// 首线为下边线, 向上拖出上边
    Bottom,
}

/// 右侧工具栏模式 (类似 PS 面板切换)
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SideTool {
    /// 谱表分块: 原子块 / 组合 / 成员
    Crop,
    /// 工程底色 (预览组合 + 右侧面板)
    Project,
    /// 蒙版遮盖 (mask_tool)
    Mask,
    /// 视频轨道编辑与导出 (score_video)
    Video,
}

/// 分块面板一次可撤操作的快照 (按「触发时所在页」入栈; 可含多页 regions).
/// 删除/复制页等结构变更另存完整 `pages`, 走 `page_struct_history`.
#[derive(Clone)]
pub(crate) struct CropSnap {
    /// 入栈顺序. 分块栈和页序栈谁的序号新, Ctrl+Z 就先撤谁.
    pub(crate) seq: u64,
    pub(crate) page_regions: HashMap<String, HashMap<String, Region>>,
    /// 页级结构快照; `Some` 时 apply 整表替换 pages (含图), 忽略 page_regions.
    pub(crate) pages: Option<Vec<Page>>,
    pub(crate) current_page_index: Option<usize>,
    pub(crate) group_masks: Option<HashMap<String, Vec<MaskRect>>>,
    pub(crate) groups: Vec<Group>,
    pub(crate) selected_region_ids: HashSet<String>,
    pub(crate) active_group_id: Option<String>,
    pub(crate) groups_manual_order: bool,
    pub(crate) staff_grouping: crate::staff_detect::StaffGrouping,
    pub(crate) staff_pack_lines: u32,
    pub(crate) staff_pack_mode: crate::staff_detect::StaffPackMode,
    pub(crate) group_guides: HashMap<String, GuideState>,
    pub(crate) group_guide_defaults: HashMap<String, GuideState>,
    pub(crate) guides_global: bool,
    pub(crate) guides_sync_positions: bool,
}

/// 蒙版全局辅助线/对齐一次操作的文档快照, 与 `UndoSnapshot::host_guide_token`
/// 配对, 供 Ctrl+Z/Y 回滚全部组合.
#[derive(Clone)]
pub(crate) struct MaskGlobalSnap {
    pub(crate) group_guides: HashMap<String, GuideState>,
    pub(crate) guides_global: bool,
    pub(crate) guides_sync_positions: bool,
    pub(crate) group_block_layout: HashMap<String, Vec<BlockAdjust>>,
    pub(crate) group_voff_shift: HashMap<String, i64>,
    pub(crate) group_masks: HashMap<String, Vec<MaskRect>>,
}

#[derive(Clone)]
pub(crate) struct GuideHistEntry {
    pub(crate) token: u64,
    pub(crate) before: MaskGlobalSnap,
    pub(crate) after: MaskGlobalSnap,
    /// 对齐等改了拼合几何, 回滚后要重拼当前页预览, 但不能 `invalidate_session`.
    pub(crate) refresh_preview: bool,
    /// 撤重状态栏用, 例如「全局辅助线操作」「同步左右」.
    pub(crate) note: &'static str,
}

#[derive(Clone, Default)]
pub(crate) struct CropHistory {
    pub(crate) undo: Vec<CropSnap>,
    pub(crate) redo: Vec<CropSnap>,
}

/// 底色面板一次可撤操作: 启用/种类/来源/会话缓存/比例/取色.
#[derive(Clone)]
pub(crate) struct BgSnap {
    pub(crate) enabled: bool,
    pub(crate) is_solid: bool,
    pub(crate) source_path: Option<PathBuf>,
    pub(crate) session_path: Option<PathBuf>,
    pub(crate) aspect_w: u32,
    pub(crate) aspect_h: u32,
    pub(crate) color: [u8; 3],
}

#[derive(Clone, Default)]
pub(crate) struct BgHistory {
    pub(crate) undo: Vec<BgSnap>,
    pub(crate) redo: Vec<BgSnap>,
}

pub(crate) enum DragKind {
    PagePan {
        last: Point<Pixels>,
    },
    Edge {
        region_id: String,
        edge: &'static str,
        /// 本轮拖边是否已压入撤销栈
        undid: bool,
    },
    /// 添加新块拖拽: 锚定边 + 活动边
    AddBlock {
        anchor_y: i32,
        role: Option<AddAnchorRole>,
        cur_y: i32,
    },
    MemberReorder {
        from: usize,
        /// move 目标下标 (remove 后再 insert 的下标)
        to: usize,
        /// 提示线画在哪一项; None = 原位无反应
        line_at: Option<usize>,
        /// true = 右边/下边, false = 左边/上边
        line_after: bool,
        start_x: f32,
        start_y: f32,
        origin_x: f32,
        origin_y: f32,
        x: f32,
        y: f32,
        armed: bool,
    },
    /// 输出组合列表竖直拖拽调序 (逻辑同 MemberReorder)
    GroupReorder {
        from: usize,
        line_at: Option<usize>,
        line_after: bool,
        start_x: f32,
        start_y: f32,
        origin_x: f32,
        origin_y: f32,
        x: f32,
        y: f32,
        armed: bool,
        /// 按下时是否按住 Ctrl (松开时用于多选, 不依赖 mouse_up 修饰键)
        ctrl: bool,
    },
    TabReorder {
        from: usize,
        to: usize,
        line_at: Option<usize>,
        line_after: bool,
        start_x: f32,
        start_y: f32,
        origin_x: f32,
        origin_y: f32,
        x: f32,
        y: f32,
        armed: bool,
    },
    /// 侧栏列表滚动条拖拽
    Scrollbar {
        which: ScrollList,
        grab: f32,
        vertical: bool,
    },
    /// 左右分隔条
    SideResize {
        start_x: f32,
        start_w: f32,
    },
    /// 标签栏横向滚动条
    TabHScroll {
        grab: f32,
    },
    /// 底色侧栏内嵌调色盘
    BgPaletteSb,
    BgPaletteHue,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScrollList {
    Region,
    Group,
    Member,
    /// 蒙版面板: 当前编辑目标内的「组合分块」列表
    MaskBlock,
    /// 操作说明对话框正文
    Help,
    /// 更新提示里的版本摘要
    Update,
    /// 「组织页面」缩略图网格
    PageOrganize,
    /// 设置里的快捷键列表
    Settings,
}

#[derive(Clone)]
pub(crate) enum DialogKind {
    Help,
    Info {
        title: String,
        body: String,
    },
    /// 关窗时有未保存改动
    UnsavedExit,
    /// 新建工程前有未保存改动
    UnsavedNew,
    /// 离开 P 图时有未应用改动
    UnsavedPhoto {
        next: Option<SideTool>,
    },
    /// 切换谱表分块 / 双页对开前确认
    SwitchLayout {
        to_spread: bool,
    },
    /// 安装更新前有未保存改动
    UnsavedUpdate,
    /// GitHub 上有更新的正式版
    UpdateAvailable {
        current: String,
        latest: String,
        url: String,
        /// 比当前新的各正式版 (新的在前): (版本号, 条目)
        changes: Vec<(String, Vec<String>)>,
        /// MSI / DMG 安装, 并且这个版本带了对应的安装包.
        can_apply: bool,
    },
}

pub(crate) enum UpdatePhase {
    Downloading,
    Applying,
    Failed(String),
    Manual,
}

pub(crate) struct UpdateDownload {
    pub received: u64,
    pub total: Option<u64>,
    pub phase: UpdatePhase,
    pub cancel: Arc<AtomicBool>,
}

pub(crate) struct TabContextMenu {
    pub(crate) page_index: usize,
    pub(crate) x: f32,
    pub(crate) y: f32,
}

pub(crate) struct TabTooltip {
    pub(crate) id: SharedString,
    pub(crate) anchor_x: f32,
    pub(crate) anchor_y: f32,
    pub(crate) anchor_w: f32,
    pub(crate) anchor_h: f32,
    pub(crate) text: SharedString,
    /// 实测宽高; 0 表示还没量到, 先用估算.
    pub(crate) measured_w: f32,
    pub(crate) measured_h: f32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ParamEdit {
    Margin,
    Threshold,
}

pub(crate) enum ImportJob {
    Pdf {
        path: PathBuf,
        scales: Vec<(f32, f32)>,
        /// `(目标宽, 目标高, 锁定宽高比)`. None 表示不在裁切后再拉齐.
        fit: Option<(u32, u32, bool)>,
        /// 1-based 页码; 空则导入全部页.
        pages: Vec<u32>,
    },
    Image {
        path: PathBuf,
        /// `(宽, 高, 锁定宽高比)`; None 表示按原像素.
        target: Option<(u32, u32, bool)>,
    },
}

pub(crate) enum PdfLoadMsg {
    Page {
        path: PathBuf,
        /// 原 PDF 0-based 页码 (文件名 `_p012` 用).
        index: usize,
        /// 本次已导入页数 (1-based).
        done: usize,
        total: usize,
        pdf_name: String,
    },
    VectorPage {
        source: crate::vector_page::VectorSource,
        bands_empty: bool,
        preview_png: PathBuf,
        index: usize,
        done: usize,
        total: usize,
        pdf_name: String,
    },
    Image {
        path: PathBuf,
        target: Option<(u32, u32, bool)>,
    },
    Done {
        pdf_name: String,
        pages: usize,
    },
    Err {
        pdf_name: String,
        message: String,
    },
    AllFinished,
}
