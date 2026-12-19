# Mô hình layer

Ghi thiết kế chuyển project từ "track chứa clip, mỗi clip tự di chuyển" sang **mô hình layer**: layer sở hữu khung và mọi chuyển động, clip chỉ là nội dung trong khung. Người đọc: người phát triển editor và agent code. Liên quan: [plan-video-editor-vi.md](plan-video-editor-vi.md), [spec-template-vi.md](spec-template-vi.md), [spec-mcp-server-vi.md](spec-mcp-server-vi.md). Code thắng tài liệu: thấy lệch thì sửa tài liệu theo code hoặc ghi backlog.

Tài liệu viết trên commit `ce6dc24` (nay trong master); code làm trên nhánh `feat/layer-model` tách từ master. Mọi link code trỏ vào code ở commit đó (trước khi đổi mô hình). Riêng mục "Câu hỏi còn mở" trỏ vào code sau giai đoạn 8. Spec giữ thiết kế và lý do; luật đã chốt và đã làm nằm ở `docs/designs/` ([LayerRules-vi.md](../designs/LayerRules-vi.md), [TimelineRules-vi.md](../designs/TimelineRules-vi.md), [McpRules-vi.md](../designs/McpRules-vi.md), [TemplateRules-vi.md](../designs/TemplateRules-vi.md)), code thắng tài liệu.

## Tóm tắt quyết định (đã chốt 2026-12-12)

1. Project dựa trên **layer**. Layer là **một khối có thời gian riêng** (điểm bắt đầu, độ dài) nằm trên một **track**; track chỉ là hàng xếp layer và quyết định thứ tự chồng, một track chứa nhiều layer nối nhau. Thường mỗi layer chứa một clip: thêm clip thì editor tự tạo layer bọc nó. Tên gọi: `Track` (hàng) và `Layer` (khối); nhóm là `Layer` kiểu `group`. (user chốt 2026-12-12) Một layer (chỉ phần hình) có một **khung** (frame) cắt mọi thứ vẽ trong nó, và giữ **toàn bộ chuyển động**: vị trí, xoay, zoom/scale, keyframe của các thuộc tính đó, motion path, bám/khoá theo vật thể tracking (cả khung đi theo vật thể). (user chốt 2026-12-12)
2. **Clip** trong layer là nội dung: mỗi clip có xoay/zoom/pan riêng (và crop trong, kiểu fit), tất cả bị khung layer cắt. Animation vào/ra ở lại **clip** và chạy trong khung. Opacity, effect, tách nền/matte, speed, reverse… ở lại clip. (user chốt 2026-12-12)
   - **Layer (kể cả nhóm) cũng có opacity và effect riêng**, áp lên ảnh đã ghép của cả layer, sau opacity/effect của clip; nhóm là layer nên dùng chung cơ chế này. Opacity layer keyframe được. (user chốt 2026-12-12)
3. Chữ: mỗi chữ là một layer riêng; khung **không** phủ cả màn hình mà ôm sát chữ (tự co giãn theo chữ); chuyển động/xoay ở mức layer. Khung chính là layer; kích thước gốc chỉ có 2 cách: đặt tay (mặc định bằng khung cha) hoặc tự co theo chữ; zoom layer áp sau kích thước gốc (xem [LayerFrame](#layerframe)). (user chốt 2026-12-12)
4. **Bỏ compound clip**, thay bằng **layer nhóm** (group): layer chứa layer con, thu gọn được trên timeline; chuyển động của nhóm áp lên mọi con, bị khung nhóm cắt. (user chốt 2026-12-12)
5. Censor và adjustment là **clip** trong một layer (không phải loại layer riêng) và chỉ tác động lên **layer chứa nó** (trong nhóm thì tác động lên nội dung của nhóm nằm dưới nó), không bao giờ tác động layer khác. Khác hiện nay (adjustment tác động mọi track bên dưới). (user chốt 2026-12-12)
6. Loại layer giữ: Video/Sticker/Text/Subtitle (để lọc nguồn, icon, inspector), thêm Group. (user chốt 2026-12-12)
7. Track âm thanh **không** là layer: có vùng âm thanh riêng. Tiếng của clip video đi theo clip đó (âm lượng/fade/filter trên clip); chuyển động layer không ảnh hưởng tiếng. (user chốt 2026-12-12)
8. Không tương thích ngược, không migration project cũ (chưa release): tăng version project. (user chốt 2026-12-12)
9. Nguyên tắc: lỗi không bao giờ bị nuốt im lặng; mọi thất bại phải hiện ở đâu và vì sao. (user chốt 2026-12-12)
10. Template: một ô chờ = một layer (tỉ lệ khung = tỉ lệ ô); media của người dùng thành nội dung lấp đầy khung. (user chốt 2026-12-12)

## Hiện trạng (ce6dc24)

- `Project` có `tracks` và `compounds` ([project.rs:19](../../crates/engine/src/project.rs#L19), [project.rs:42](../../crates/engine/src/project.rs#L42)); chỉ đọc đúng `SUPPORTED_VERSION = 1` ([project.rs:13](../../crates/engine/src/project.rs#L13)).
- `TrackKind` gồm Video/Audio/Sticker/Text ([project.rs:162](../../crates/engine/src/project.rs#L162)); track âm thanh nằm chung danh sách với track hình. `Track` có `kind`, `clips`, `transitions`, `locked`, `hidden`, `subtitle` ([project.rs:216](../../crates/engine/src/project.rs#L216)).
- `Clip` giữ cả nội dung lẫn chuyển động ([project.rs:253](../../crates/engine/src/project.rs#L253)): `placement` ([project.rs:292](../../crates/engine/src/project.rs#L292)), `motion` (opacity, rotation, keyframes, path — [keyframe.rs:192](../../crates/engine/src/keyframe.rs#L192)), `follow`/`lock` ([project.rs:327](../../crates/engine/src/project.rs#L327), [project.rs:332](../../crates/engine/src/project.rs#L332)), `crop` ([project.rs:353](../../crates/engine/src/project.rs#L353)).
- `ClipPlacement` là x, y, width theo phần khung xuất ([project.rs:1324](../../crates/engine/src/project.rs#L1324)). `ce6dc24` đổi `ClipCrop` sang đo trên hộp đặt của chính clip ([project.rs:1338](../../crates/engine/src/project.rs#L1338)) để crop đi theo clip; trên clip compound, crop đóng vai khung layer.
- Thuộc tính keyframe được: X, Y, Width, Opacity, Rotation ([keyframe.rs:140](../../crates/engine/src/keyframe.rs#L140)). `ClipTransform` gộp placement, opacity, rotation, shift, zoom, follow ([keyframe.rs:241](../../crates/engine/src/keyframe.rs#L241)); `transform_at` tính theo thời gian ([keyframe.rs:380](../../crates/engine/src/keyframe.rs#L380)).
- Lịch: `layers_at_frame` trả mỗi track một `Layer` (clip hoặc transition) ([schedule.rs:126](../../crates/engine/src/schedule.rs#L126), [schedule.rs:153](../../crates/engine/src/schedule.rs#L153)); follow/lock đổi transform ở [schedule.rs:218](../../crates/engine/src/schedule.rs#L218), [schedule.rs:234](../../crates/engine/src/schedule.rs#L234).
- Render: vòng ghép theo track, censor và adjustment sửa `canvas` của mọi track bên dưới ([render.rs:565-591](../../crates/engine/src/render.rs#L565-L591)); compound vẽ qua `compound_layer` ([render.rs:593](../../crates/engine/src/render.rs#L593), [render.rs:626](../../crates/engine/src/render.rs#L626)); clip thường qua `render_layer` ([render.rs:402](../../crates/engine/src/render.rs#L402)).
- Compositor D3D12: `place` ([compositor.rs:1609](../../crates/d3d12-backend/src/compositor.rs#L1609)), `crop` ([compositor.rs:1628](../../crates/d3d12-backend/src/compositor.rs#L1628)), `place_rotated` ([compositor.rs:1968](../../crates/d3d12-backend/src/compositor.rs#L1968)), `place_canvas` cho khung compound ([compositor.rs:2320](../../crates/d3d12-backend/src/compositor.rs#L2320)).

## Hệ toạ độ

Mọi toạ độ trong project dùng **quy ước UV của GPU: 0..1, gốc ở góc trên trái, y hướng xuống**, trùng với cách shader lấy mẫu texture (user chốt 2026-12-12):

- `(0, 0)` là góc trên trái, `(1, 1)` góc dưới phải, `(0.5, 0.5)` là tâm của hình chiếu tới (khung cha với vị trí layer, khung layer với tâm xoay và pan, nguồn với crop/censor/tracking). Góc xoay dương theo chiều kim đồng hồ.
- Mỗi trục chuẩn hoá theo cạnh của chính nó, nên trên khung không vuông một đơn vị x và một đơn vị y dài khác nhau tính bằng pixel; phép xoay đổi sang pixel trước khi quay để hình không méo.
- Áp cho: vị trí và độ dời layer (`x`, `y`, path `x`/`y`), tâm xoay (`anchor`, `anchor_x`/`anchor_y`), `pan` nội dung, `crop` nguồn, điểm censor, hộp/điểm tracking, toạ độ trong tham số effect, toạ độ của MCP và template. Code hiện tại vốn dùng quy ước này, nên giữ nguyên.
- **Không đổi qua lại** ở đâu cả: toạ độ project đi thẳng vào uniform của shader. Shader giữ quy ước GPU (UV 0..1 khi lấy mẫu, NDC -1..1 cho đỉnh do phần dùng chung lo), không viết lại shader nào; tham số filter FFmpeg cũng cùng nghĩa.
- Manifest vẫn nên phân biệt tham số **điểm** với vectơ (`"type": "point"` cho `center`, `anchor`, `pivot`, `p0`/`p1`…; `vec2` cho `direction`, `size`…) để overlay player cho kéo điểm trực tiếp trên khung hình; giá trị không đổi hệ. Việc này không bắt buộc cho mô hình layer, làm sau được.
- **Không áp** (giữ đơn vị riêng): những gì tính theo pixel (cỡ canvas, cỡ xuất, cỡ chữ, độ dày nét, bán kính blur tính bằng pixel), góc (độ), thời gian (giây/tick, `p` 0..1), hệ số (`scale`, `zoom`, `opacity`).
- **Độ dài** như `frame.width`, `padding` là tỉ lệ so với cạnh khung cha: `width: 1` = bằng khung cha.
- Phương trình dao động quanh tâm viết quanh 0.5, vd `anchor_x = 0.5 + 0.3*sin(2*pi*p)`.

## Mô hình dữ liệu

### Project

- `version` tăng lên 2; bộ đọc chỉ nhận 2, gặp 1 thì báo lỗi rõ "project cũ, không hỗ trợ" (quyết định 8, 9). Không có đường chuyển đổi.
- `tracks: Vec<Track>` phần hình; thứ tự: phần tử đầu là track dưới cùng (giữ quy ước hiện tại). `Track` gồm `layers: Vec<Layer>` (sắp theo `start`, không chồng nhau), `transitions` giữa hai layer kề nhau, `locked`, `hidden`, `name`. Track không có `kind`: mọi loại layer đặt chung được.
- `audio_tracks: Vec<AudioTrack>` cho vùng âm thanh (quyết định 7). Clip video trên layer vẫn phát tiếng của nó.
- `compounds` bị xoá (quyết định 4), cùng `COMPOUND_SOURCE_PREFIX` ([project.rs:72](../../crates/engine/src/project.rs#L72)).

### Layer

| Trường | Ý nghĩa |
|---|---|
| `id` | Số định danh bền của layer trong project (dùng cho chọn, undo, MCP, template), không đổi khi sắp xếp lại (user chốt 2026-12-12). |
| `kind` | `video` / `sticker` / `text` / `subtitle` / `group` (quyết định 6). |
| `name` | Tên tuỳ chọn hiện trên khối. |
| `start`, `duration` | Vị trí và độ dài khối trên track (thời gian project). Mọi thời gian bên trong layer (clip, keyframe, path, con của nhóm) tính **từ đầu layer**, nên kéo layer thì nội dung và chuyển động đi theo (user chốt 2026-12-12). |
| `frame` | `LayerFrame`: khung cắt. |
| `motion` | `LayerMotion`: vị trí, xoay, scale, opacity, keyframe (X/Y/Scale/Rotation/Opacity), path, follow/lock. |
| `effects` | Effect áp lên ảnh đã ghép của layer (như `Clip::effects`, nhưng cho cả layer/nhóm). |
| `clips`, `transitions` | Với layer thường: các clip nối nhau trong layer (`start` của clip tính từ đầu layer) và transition giữa chúng; thường chỉ một clip. Layer `group` không có clip. |
| `tracks` | Chỉ với `group`: các track con (mỗi track chứa layer con), như một timeline lồng; thời gian con tính từ đầu nhóm. |
| `collapsed` | Chỉ với `group`: trạng thái thu gọn trên timeline (lưu trong project để F5/mở lại giữ nguyên). |
| `subtitle` | Như `SubtitleTrack` hiện nay, với `kind: subtitle`. |
| `slot` | Ô chờ template (quyết định 10), chuyển từ `Clip::slot` lên layer. |

### LayerFrame

Khung chính là layer: hình chữ nhật cắt mọi thứ bên trong. Chỉ có 2 cách xác định kích thước gốc (kích thước khi zoom = 100%) (user chốt 2026-12-12):

- **Đặt tay**: `width` (phần chiều rộng của khung cha — khung xuất, hoặc khung nhóm chứa nó) và `aspect` (rộng/cao). Layer mới tạo mặc định bằng đúng khung cha (`width: 1`, `aspect` của khung cha); muốn ô nhỏ thì kéo nhỏ lại. Áp cho video, ảnh, sticker, nhóm, ô collage, ô template.
- **Tự co theo chữ** (`auto_size: true`, chỉ layer chữ, mặc định bật): kích thước gốc tính từ chữ, font, cỡ chữ cộng lề `padding`. Kéo tay kích thước thì tự tắt `auto_size` và chuyển sang đặt tay. Khi chữ có animation (phình ra, bay ra ngoài hộp tĩnh), khung ôm **hộp lớn nhất của cả animation** để chữ không bị cắt (user chốt 2026-12-12).
- **Nội dung đẩy khung** (user chốt 2026-12-19): `auto_size` mở rộng thành tuỳ chọn của mọi layer chữ, phụ đề, video, sticker (mặc định bật cho chữ và phụ đề, tắt cho video/ảnh/sticker; censor/adjustment không có; nhóm chưa cho). Khung nở quanh **điểm neo**. Luật chi tiết ở [LayerRules-vi.md](../designs/LayerRules-vi.md) mục "Khung, chuyển động, nội dung".
- **Zoom của layer áp sau kích thước gốc**: khung và nội dung cùng to/nhỏ theo một tỉ lệ, nên zoom không bao giờ làm khung cắt chữ. Đổi cỡ chữ là sửa nội dung (kích thước gốc tính lại); zoom layer chỉ phóng to khi hiển thị. Chữ được vẽ ở độ phân giải cuối cùng trên khung xuất (zoom 200% thì vẽ cỡ chữ gấp đôi thật), không phóng ảnh chữ nhỏ lên, để không mờ (user chốt 2026-12-12).
- Layer phụ đề: rộng bằng khung xuất, cao vừa dải chữ ở đáy, không nhảy kích thước theo từng câu (user chốt 2026-12-12).
- `clip_content: bool` luôn true trong bản đầu (không có tuỳ chọn tắt cắt); giữ ý nghĩa cắt cho rõ ràng.

### LayerMotion

- Tĩnh: `x`, `y` (vị trí **điểm neo** của khung trong hệ 0..1 của khung cha; `0.5, 0.5` = giữa; neo mặc định ở giữa khung nên khi đó là tâm khung, user chốt 2026-12-19), `scale`, `rotation` (độ, chiều kim đồng hồ), `skew_x`, `skew_y` (độ kéo xiên khung thành hình bình hành, mặc định 0; user chốt 2026-12-12), `anchor` (điểm neo trong hệ 0..1 của khung layer, mặc định `0.5, 0.5` = tâm: điểm `x`, `y` đặt, điểm scale/skew/xoay quanh, điểm đứng yên khi nội dung đẩy khung; một điểm neo duy nhất như After Effects, user chọn, user chốt 2026-12-19).
- `keyframes: BTreeMap<LayerProperty, Vec<Keyframe>>` với `LayerProperty = X | Y | Scale | Rotation | SkewX | SkewY | Opacity`; dùng lại `Keyframe`, `sample_keyframes`, `upsert_keyframe` ([keyframe.rs:66](../../crates/engine/src/keyframe.rs#L66), [keyframe.rs:76](../../crates/engine/src/keyframe.rs#L76), [keyframe.rs:126](../../crates/engine/src/keyframe.rs#L126)). Thời gian keyframe tính từ đầu layer (user chốt 2026-12-12).
- `path: Option<MotionPath>` ([motion_path.rs:35](../../crates/engine/src/motion_path.rs#L35)): biến `t` là giây từ đầu layer, `d` là `duration` của layer. Path là bộ **phương trình** theo `t`/`d`/`p` (biểu thức `gpufx-expr` như hiện nay) cho cả khung:
  - `x`, `y`: độ dời của khung (phần khung cha, 1 = cả cạnh khung cha), cộng lên vị trí tĩnh/keyframe.
  - `rotation`: góc xoay theo phương trình, cộng lên `rotation` tĩnh/keyframe; có biến `dir` (hướng đi của path) như hiện nay.
  - `anchor_x`, `anchor_y` (mới): **tâm xoay theo phương trình riêng**, toạ độ tâm xoay trong hệ 0..1 của khung layer, **thay** `anchor` tĩnh khi có (rỗng = dùng `anchor` tĩnh); tâm xoay đổi theo thời gian mà khung không bị kéo dời (chỉ điểm quay đổi). Tâm xoay cũng áp cho scale và skew. (user chốt 2026-12-12)
  - `scale_x`, `scale_y` (mới): **kéo giãn theo phương trình**, hệ số nhân riêng cho chiều ngang/dọc của cả khung (rỗng = 1), nhân lên `scale` tĩnh/keyframe; hai hệ số khác nhau thì khung và nội dung méo theo (stretch ở cấp layer, khác `fit: stretch` của nội dung vốn chỉ ép nguồn vào khung). (user chốt 2026-12-12)
  - `skew_x`, `skew_y` (mới): **kéo xiên theo phương trình**, độ, cộng lên `skew_x`/`skew_y` tĩnh/keyframe. (user chốt 2026-12-12)
  - Biểu thức sai thì `validate` báo lỗi có layer id và tên trường (`PathField` thêm `AnchorX`/`AnchorY`/`ScaleX`/`ScaleY`/`SkewX`/`SkewY`); giá trị không hữu hạn tại một thời điểm thì render báo lỗi có layer id, trường và thời điểm, không coi như 0 như code hiện nay (quyết định 9; user chốt 2026-12-12).
- `follow: Option<Follow>`, `lock: Option<TrackLock>` ([tracking.rs:137](../../crates/engine/src/tracking.rs#L137), [tracking.rs:171](../../crates/engine/src/tracking.rs#L171)): cả khung bám vật thể. Vật thể được tracking trên nguồn của một clip (`TrackLink` [tracking.rs:109](../../crates/engine/src/tracking.rs#L109)), nên ánh xạ nguồn→thời gian project lấy qua clip đó.

### Nội dung clip (ClipContent)

Thay `placement` + `crop` + phần chuyển động trong `ClipMotion`:

| Trường | Ý nghĩa |
|---|---|
| `fit` | `cover` (lấp khung, cắt phần thừa — mặc định), `contain` (vừa khung, viền trong suốt), `stretch` (ép nguồn vào đúng khung, méo theo ngang/dọc; user chốt 2026-12-12). |
| `pan` | `[x, y]` vị trí tâm nội dung trong hệ 0..1 của khung (mặc định `0.5, 0.5`). |
| `zoom` | Nhân thêm trên kích thước `fit`. |
| `rotation` | Xoay nội dung trong khung. |
| `crop` | Hình chữ nhật trong nguồn (hệ 0..1 của nguồn, `left/top/right/bottom`, mặc định 0,0,1,1) trước khi fit; thay `ClipCrop` đo trên hộp của `ce6dc24`. |
| `keyframes` | `ContentProperty = PanX | PanY | Zoom | Rotation | Opacity`. Opacity ở lại clip (quyết định 2). Tính từ đầu clip như hiện nay. |

Các trường còn lại của `Clip` giữ nguyên: `effects`, `speed`, `ramp`, `freeze`, `reverse`, `matte`, `animation`, `text`, `censor`, âm thanh (`gain_db`, `muted`, `fade_in/out`, `denoise`, `voice`, `audio_filter`). Bỏ khỏi clip: `placement`, `crop`, `follow`, `lock`, `motion.path`, keyframe X/Y/Width, `slot` (lên layer).

### Hình dạng JSON (phác thảo)

```json
{
  "version": 2,
  "output": { "width": 1080, "height": 1920, "frame_rate": "30/1" },
  "tracks": [
    { "layers": [
      {
        "id": 1, "kind": "video", "start": 0, "duration": 90000,
        "frame": { "width": 1 },
        "motion": {},
        "clips": [ { "source": "a.mp4", "start": 0, "source_in": 0, "duration": 90000,
                     "content": { "fit": "cover", "zoom": 1.2, "pan": [0.55, 0.5] } } ],
        "transitions": []
      }
    ] },
    { "layers": [
      {
        "id": 2, "kind": "group", "name": "Che mặt", "collapsed": true, "start": 30000, "duration": 60000,
        "frame": { "width": 0.6, "aspect": 1.0 },
        "motion": { "x": 0.5, "y": 0.4, "keyframes": { "rotation": [ { "at": 0, "value": 0 }, { "at": 30000, "value": 15 } ] } },
        "tracks": [
          { "layers": [ { "id": 3, "kind": "video", "start": 0, "duration": 60000, "frame": { "width": 1 }, "clips": [ { "source": "b.mp4", "start": 0, "source_in": 0, "duration": 60000 } ] } ] },
          { "layers": [ { "id": 4, "kind": "sticker", "start": 0, "duration": 60000, "frame": { "width": 1 }, "clips": [ { "source": "censor", "start": 0, "duration": 60000, "censor": { "shape": "rect", "points": [] } } ] } ] }
        ]
      }
    ] },
    { "layers": [
      {
        "id": 5, "kind": "text", "start": 0, "duration": 30000,
        "frame": { "auto_size": true, "padding": 0.02 },
        "motion": { "x": 0.5, "y": 0.85, "follow": null },
        "clips": [ { "source": "text", "start": 0, "duration": 30000, "text": { "content": "Xin chào" }, "animation": { "in": "fade" } } ]
      },
      {
        "id": 6, "kind": "text", "start": 30000, "duration": 30000,
        "frame": { "auto_size": true, "padding": 0.02 },
        "motion": { "x": 0.5, "y": 0.15 },
        "clips": [ { "source": "text", "start": 0, "duration": 30000, "text": { "content": "Câu thứ hai" } } ]
      }
    ] }
  ],
  "audio_tracks": [ { "clips": [ { "source": "music.mp3", "start": 0, "source_in": 0, "duration": 150000 } ] } ]
}
```

## Render và thứ tự ghép

Với mỗi khung hình, duyệt track từ dưới lên; trên mỗi track lấy layer đang phủ thời điểm đó (hoặc cặp layer đang chạy transition); mỗi layer cho ra một ảnh đã đặt lên khung xuất rồi ghép lên `canvas`:

1. **Nội dung → canvas khung.** Tạo ảnh trong suốt cỡ khung (pixel = kích thước khung khi `scale = 1` nhân độ phân giải xuất; layer chữ `auto_size` lấy từ hộp lớn nhất của chữ). Vẽ từng clip đang hiện vào đó theo `ClipContent`: `crop` trên nguồn → `fit` vào khung → `zoom`, `pan`, `rotation` quanh tâm khung → effect, matte, opacity, animation vào/ra của clip. Phần ra ngoài khung bị cắt vì canvas chỉ có cỡ khung.
2. **Transition** giữa hai clip trên cùng layer chạy trong canvas khung (cả hai bên đã fit vào khung), không chạy trên khung xuất (quyết định 2). `LayerContent::Transition` ([schedule.rs:110](../../crates/engine/src/schedule.rs#L110)) giữ nguyên ý, đổi đích vẽ. Transition giữa **hai layer kề nhau trên cùng track** chạy trên khung xuất, giữa hai ảnh đã đặt theo chuyển động của từng layer (bước 5).
3. **Censor / adjustment** của layer: clip censor hoặc adjustment trên một layer sửa canvas khung **của chính layer đó** (nội dung clip dưới nó trong cùng layer thì không có, vì một layer chỉ hiện một clip một lúc; nên ý nghĩa thực tế nằm ở nhóm, xem mục dưới). Trong layer nhóm: layer con kiểu censor/adjustment sửa canvas nhóm đã ghép từ các con nằm dưới nó.
4. **Effect và opacity cấp layer**: chạy `layer.effects` theo thứ tự lên canvas khung đã ghép (sau censor/adjustment), rồi nhân `layer.opacity` (keyframe được) khi đặt canvas ở bước 5. Clip opacity × layer opacity × opacity các nhóm cha. Effect cấp layer làm mất đường nhanh (cần canvas trung gian). Nhóm dùng y hệt (user chốt 2026-12-12).
5. **Đặt canvas lên khung xuất** theo `LayerMotion` tại thời điểm: tâm `(x, y)`, `scale`, `rotation` quanh `anchor`, cộng path và follow/lock. Dùng lại đường xoay/đặt của `place_rotated` ([compositor.rs:1968](../../crates/d3d12-backend/src/compositor.rs#L1968)) và `place_canvas` ([compositor.rs:2320](../../crates/d3d12-backend/src/compositor.rs#L2320)).
6. **Nhóm**: canvas nhóm cỡ khung nhóm; duyệt track con như ở cấp project với thời gian tính từ đầu nhóm; mỗi con vẽ như bước 1–5 nhưng "khung xuất" của con là khung nhóm; xong đặt canvas nhóm theo `LayerMotion` của nhóm. Đệ quy; giới hạn độ sâu 8 cấp, vượt thì `validate` báo lỗi có đường dẫn layer (user chốt 2026-12-12).

Toán (một chiều, không xoay): khung có cỡ `Fw × Fh` pixel; nguồn `Sw × Sh` sau crop; `cover` cho hệ số `k = max(Fw/Sw, Fh/Sh) × zoom`; tâm nội dung ở pixel `(pan.x·Fw, pan.y·Fh)`; toạ độ `u` sang pixel `u·F`. Đặt layer: pixel `p` của canvas sang khung xuất bằng `T(x,y) · T(anchor) · R(rotation) · K(skew_x, skew_y) · S(scale·scale_x, scale·scale_y) · T(-anchor)` với `rotation`, `anchor`, `skew`, `scale_x/y` đã tính phần phương trình tại thời điểm đó (`K` là ma trận kéo xiên); `stretch` dùng hệ số riêng `Fw/Sw`, `Fh/Sh` cho hai chiều. Có xoay thì ma trận đầy đủ như `place_rotated`.

**Đường nhanh** (tối ưu bên trong, không phải một kiểu khung): layer bằng đúng khung xuất, không chuyển động (scale 1, không xoay, không xiên, không keyframe/path/follow), không nằm trong nhóm có chuyển động → canvas khung chính là khung xuất, vẽ thẳng nội dung lên khung xuất như hiện nay, không cần ảnh trung gian. Đây là trường hợp phổ biến (video nền), phải giữ chi phí như `place` hiện tại ([compositor.rs:1609](../../crates/d3d12-backend/src/compositor.rs#L1609)).

Lỗi: mọi bước trả `RenderError` có layer id, clip và lý do; không được thay ảnh trống khi lỗi (quyết định 9). Compositor không hỗ trợ (backend thử nghiệm) thì báo lỗi như `censor` hiện nay ([render.rs:130](../../crates/engine/src/render.rs#L130)).

## Censor và adjustment (khác hiện nay)

- Hiện nay: clip adjustment sửa ảnh của **mọi** track bên dưới ([render.rs:578-590](../../crates/engine/src/render.rs#L578-L590)); censor cũng vậy ([render.rs:565-576](../../crates/engine/src/render.rs#L565-L576)).
- Mới: chỉ tác động nội dung layer chứa nó (quyết định 5). Một layer chỉ hiện một clip mỗi lúc, nên muốn che một video thì **đặt video và censor vào chung một nhóm**: nhóm { layer censor (trên), layer video (dưới) }. Censor chỉ che video đó, các layer ngoài nhóm không bị ảnh hưởng. Adjustment tương tự: nhóm { adjustment, các layer cần chỉnh }.
- Muốn chỉnh màu cả video: đặt mọi layer vào một nhóm bằng khung xuất và thêm layer adjustment trên cùng trong nhóm.
- Lệnh "Thêm censor" / "Thêm adjustment" trên UI và MCP **không tự bọc nhóm** (user chốt 2026-12-12): chỉ tạo layer censor/adjustment mới ở chỗ đang chọn (trên track hiện tại, hoặc trong nhóm đang mở). Người dùng muốn giới hạn tác động thì tự chọn các layer rồi bấm Nhóm. Censor/adjustment nằm ở cấp ngoài cùng (không trong nhóm) thì không có gì để tác động; editor hiện cảnh báo ngay trên layer đó và trong inspector ("chưa nằm trong nhóm nên không tác động layer nào"), kèm nút Nhóm, không im lặng (quyết định 9).

## Ánh xạ tính năng hiện có

| Tính năng | Code hiện nay | Mới |
|---|---|---|
| Vị trí/kích thước clip (`placement`) | [project.rs:292](../../crates/engine/src/project.rs#L292), [edit.rs:1243](../../crates/engine/src/edit.rs#L1243) | Layer: `motion.x/y/scale` + `frame`. |
| Đặt theo keyframe (`set_placement_at`) | [edit.rs:1405](../../crates/engine/src/edit.rs#L1405) | Layer: keyframe X/Y/Scale. |
| Keyframe X/Y/Width/Rotation | [keyframe.rs:140](../../crates/engine/src/keyframe.rs#L140), [edit.rs:1326](../../crates/engine/src/edit.rs#L1326) | Layer (X/Y/Scale/Rotation, thêm SkewX/SkewY). |
| Keyframe Opacity | như trên | Clip. |
| Xoay tĩnh | [keyframe.rs:192](../../crates/engine/src/keyframe.rs#L192) | Layer; clip có thêm xoay nội dung riêng. |
| Motion path | [motion_path.rs:35](../../crates/engine/src/motion_path.rs#L35), [edit.rs:1272](../../crates/engine/src/edit.rs#L1272) | Layer. |
| Follow vật thể | [tracking.rs:137](../../crates/engine/src/tracking.rs#L137), [edit.rs:1871](../../crates/engine/src/edit.rs#L1871), [schedule.rs:218](../../crates/engine/src/schedule.rs#L218) | Layer. |
| Lock khung theo vật thể (ổn định) | [tracking.rs:171](../../crates/engine/src/tracking.rs#L171), [schedule.rs:234](../../crates/engine/src/schedule.rs#L234) | Layer: cả khung bám vật thể, như follow (user chốt 2026-12-12). |
| Ken Burns | [ken_burns.rs:65](../../crates/engine/src/ken_burns.rs#L65), [edit.rs:1284](../../crates/engine/src/edit.rs#L1284), [inspector.rs:926](../../crates/gpufx-editor/src/ui/inspector.rs#L926) | Clip: keyframe Zoom/Pan nội dung. |
| Auto reframe | [reframe.rs:126](../../crates/engine/src/reframe.rs#L126), [reframe.rs:153](../../crates/engine/src/reframe.rs#L153) | Clip: keyframe Pan nội dung (khung = cả màn hình). |
| Crop (`ClipCrop`, `ce6dc24`) | [project.rs:1338](../../crates/engine/src/project.rs#L1338), [edit.rs:1053](../../crates/engine/src/edit.rs#L1053), [compositor.rs:1628](../../crates/d3d12-backend/src/compositor.rs#L1628) | Hai nghĩa tách ra: crop nguồn → `content.crop`; "khung cắt di chuyển" → `LayerFrame`. |
| Compound clip | [project.rs:53](../../crates/engine/src/project.rs#L53), [edit.rs:1699](../../crates/engine/src/edit.rs#L1699), [edit.rs:1767](../../crates/engine/src/edit.rs#L1767), [render.rs:626](../../crates/engine/src/render.rs#L626) | Bỏ; thay bằng layer nhóm. |
| Adjustment | [render.rs:578](../../crates/engine/src/render.rs#L578) | Clip, chỉ tác động layer/nhóm chứa nó. |
| Censor | [project.rs:475](../../crates/engine/src/project.rs#L475), [render.rs:565](../../crates/engine/src/render.rs#L565) | Clip, như adjustment. |
| Animation vào/ra | [project.rs:303](../../crates/engine/src/project.rs#L303), `clip_animation.rs` | Clip, chạy trong khung. |
| Opacity, effect | [project.rs:253-323](../../crates/engine/src/project.rs#L253-L323) | Cả hai: clip (nội dung) và layer/nhóm (ảnh đã ghép của layer). |
| Matte, speed, ramp, reverse, freeze | [project.rs:253-323](../../crates/engine/src/project.rs#L253-L323) | Clip. |
| Âm thanh của clip (gain, fade, denoise, voice, filter) | [project.rs:266-314](../../crates/engine/src/project.rs#L266-L314) | Clip; không chịu ảnh hưởng chuyển động layer. |
| Track âm thanh | [project.rs:162](../../crates/engine/src/project.rs#L162) | `audio_tracks` riêng. |
| Chữ | `text_clip.rs`, [project.rs:299](../../crates/engine/src/project.rs#L299) | Layer `text`, `auto_size` bật; một chữ một layer. |
| Phụ đề | [project.rs:244](../../crates/engine/src/project.rs#L244), `subtitle_track.rs` | Layer `subtitle`; rộng bằng khung xuất, cao vừa dải chữ ở đáy. |
| Ô chờ template | [project.rs:342](../../crates/engine/src/project.rs#L342), [template_apply.rs:154](../../crates/gpufx-editor/src/template_apply.rs#L154), [template_apply.rs:173](../../crates/gpufx-editor/src/template_apply.rs#L173) | Layer (`slot`), khung = tỉ lệ ô. |

### Thiết kế tạm của ce6dc24 trở thành gì

- `ClipCrop` đo trên hộp clip (để khung cắt đi theo clip) là cách giả lập "khung layer" trên mô hình cũ. Trong mô hình mới phần "khung đi theo chuyển động" là `LayerFrame` + `LayerMotion`; `ClipCrop` chỉ còn nghĩa cắt nguồn (`content.crop`, đo trên nguồn, không đổi theo chuyển động).
- Clip compound dùng crop như khung layer, với các clip bên trong tự di chuyển: đúng là layer nhóm. Bỏ compound, `compounds`, `compound_project` ([project.rs:1792](../../crates/engine/src/project.rs#L1792)), `ClipRenderer::compounds` ([render.rs:487](../../crates/engine/src/render.rs#L487)), `compound_base`.
- `ClipCrop::of_area` ([project.rs:1355](../../crates/engine/src/project.rs#L1355)) và `slot_crop` ([template_apply.rs:173](../../crates/gpufx-editor/src/template_apply.rs#L173)) không cần nữa: template đặt khung theo ô và nội dung `cover`.

## Ảnh hưởng

### Thao tác sửa và undo (`edit.rs`)

- `ClipKey { track, clip }` thành `ClipKey { layer: LayerId, clip }`; layer đánh địa chỉ bằng `id` bền, không bằng chỉ số (cây nhóm làm chỉ số không ổn định) (user chốt 2026-12-12). Âm thanh: `AudioClipKey { track, clip }`.
- Thao tác mới: `add_layer(kind, parent)`, `move_layer(id, parent, index)`, `group_layers(ids)` / `ungroup(id)` (thay `make_compound` [edit.rs:1699](../../crates/engine/src/edit.rs#L1699) / `break_compound` [edit.rs:1767](../../crates/engine/src/edit.rs#L1767)), `set_layer_frame`, `set_layer_motion`, `set_layer_keyframe`, `set_layer_path`, `set_layer_follow`, `set_clip_content`, `set_content_keyframe`.
- `add_track` ([edit.rs:363](../../crates/engine/src/edit.rs#L363)) giữ cho track hình, thêm `add_audio_track`.
- Thao tác thời gian trên layer: `move_layer_time(id, start, track)` dời cả khối (clip, keyframe, path đi theo vì tính từ đầu layer); `trim_layer(id, edge, t)` cắt khối và **cắt luôn clip bên trong** theo, keyframe giữ nguyên thời điểm trên project (cắt mép trái thì trừ bù vào thời gian keyframe và clip); `split_layer(id, t)` tách thành hai layer, mỗi bên chép khung/chuyển động/effect và nhận phần clip, keyframe của mình (bên phải dời mốc). Trim/split clip bên trong layer không đổi `start`/`duration` của layer, trừ khi clip vượt ra ngoài thì layer nới theo.
- Thả media lên timeline: tạo layer mới bọc một clip, `duration` bằng clip. Thả nối vào sau layer có sẵn trên cùng track: tạo layer mới (không nhét vào layer cũ); muốn nhiều clip chung một khung thì thả vào trong khối layer (vùng giữa khối).
- Mỗi thao tác vẫn trả `Project` mới, một bước undo; lỗi qua `EditError` có layer id (quyết định 9). Gom nhóm phải giữ nguyên hình đang thấy (chuyển động của các con không đổi, nhóm mới bằng khung cha, không chuyển động).
- Chèn/kéo clip: clip chỉ vào layer có `kind` nhận nguồn (`accepts_source` [project.rs:191](../../crates/engine/src/project.rs#L191) giữ lại, bỏ nhánh Audio/compound). Thả media lên vùng trống tạo layer mới. Kéo clip sang layer khác **không bù vị trí**: clip giữ `ClipContent`, hình nằm theo khung layer mới (user chốt 2026-12-12).
- Nhóm nhận **mọi loại** layer con, không lọc theo `kind` (user chốt 2026-12-12). Layer phụ đề trong nhóm rộng bằng khung nhóm; khuyến nghị để phụ đề ở cấp ngoài cùng, không chặn.

### Keyframe

- Hai họ: `LayerProperty` (thời gian từ đầu layer) và `ContentProperty` (từ đầu clip). Cắt/trim clip không chạm keyframe layer; dời clip trong layer không dời keyframe layer; dời layer thì mọi thứ đi theo.
- Bake follow thành keyframe (`track_bake_keyframes`) ghi vào keyframe layer.

### Inspector

- Chọn header layer → tab **Layer**: khung (rộng, tỉ lệ, tự co theo chữ), vị trí, scale, xoay, opacity, effect của layer, keyframe, path, follow. Chọn clip → tab **Nội dung** (fit, pan, zoom, xoay, crop, opacity), cộng các tab Hình/Âm thanh/Animation hiện có ([inspector.rs:190-236](../../crates/gpufx-editor/src/ui/inspector.rs#L190-L236)). Chọn clip vẫn có lối tắt sang tab Layer của layer chứa nó.
- `crop_rows` ([inspector.rs:440](../../crates/gpufx-editor/src/ui/inspector.rs#L440)) và Ken Burns ([inspector.rs:926](../../crates/gpufx-editor/src/ui/inspector.rs#L926)) chuyển vào tab Nội dung. Menu gộp/tách compound ([inspector.rs:501-606](../../crates/gpufx-editor/src/ui/inspector.rs#L501-L606)) thành Nhóm/Bỏ nhóm.

### Timeline

- Mỗi hàng là một track; layer hiện thành **khối** trên hàng, clip là các đoạn bên trong khối (layer một clip thì khối và clip trùng nhau, chỉ vẽ một viền). Bấm viền/thanh trên của khối chọn layer, bấm thân chọn clip.
- Header track ([timeline_panel.rs:1098](../../crates/gpufx-editor/src/ui/timeline_panel.rs#L1098)) giữ khoá/ẩn và kéo đổi thứ tự track.
- Khối nhóm có nút mở rộng: mở thì hiện các track con thụt lề ngay dưới hàng của nhóm; thu gọn thì hiện một dải tóm tắt.
- Kéo khối sang track khác hoặc vào trong nhóm đang mở.
- Vùng âm thanh riêng phía dưới, có đường chia; clip video hiện dải sóng âm trong chính clip (tiếng theo clip).
- Chọn, cuộn, mục mở giữ trong trạng thái phiên như hiện nay.

### Overlay player

- Chọn layer: kéo khung (di chuyển), góc (scale), núm xoay; trong `placement.rs` ([placement.rs](../../crates/gpufx-editor/src/ui/placement.rs)) thay hộp clip bằng hộp khung.
- Chọn clip: kéo trong khung = pan nội dung, cuộn/góc = zoom nội dung; vẽ phần nội dung bị cắt mờ ngoài khung để thấy.
- Overlay censor ([censor_overlay.rs](../../crates/gpufx-editor/src/ui/censor_overlay.rs)) và tracking ([tracking_overlay.rs](../../crates/gpufx-editor/src/ui/tracking_overlay.rs)) tính toạ độ qua khung layer.

### MCP

- Tool mới: `layer_add`, `layer_remove`, `layer_move`, `layer_group`, `layer_ungroup`, `layer_set_frame`, `layer_set_transform`, `layer_keyframe_set/remove`, `layer_set_path`, `layer_follow_set/clear`, `clip_set_content`.
- Đổi: `clip_set_transform`, `keyframe_set`, `clip_set_path`, `clip_follow_set`, `clip_lock_set`, `clip_ken_burns`, `clip_auto_reframe` ([tools.rs:1352-1393](../../crates/gpufx-editor/src/mcp/tools.rs#L1352-L1393)); `track_add` ([tools.rs:1317](../../crates/gpufx-editor/src/mcp/tools.rs#L1317)) thành `layer_add` + `audio_track_add`; `adjustment_add`, `censor_add` ([tools.rs:1371-1372](../../crates/gpufx-editor/src/mcp/tools.rs#L1371-L1372)) nhận `layer`/nhóm đích, không tự bọc nhóm; kết quả trả kèm cảnh báo `no_effect` khi layer mới nằm ở cấp ngoài cùng.
- Bỏ: `compound_make`, `compound_break` ([tools.rs:1369-1370](../../crates/gpufx-editor/src/mcp/tools.rs#L1369-L1370)).
- Địa chỉ clip trong tool: `{layer: <id>, clip: <index>}`; `project_get` trả cây layer.
- Cập nhật [spec-mcp-server-vi.md](spec-mcp-server-vi.md): bảng tool, bỏ mục `compound_make` và `compound_break`, thêm mục layer; mã lỗi mới `layer_not_found`, `wrong_layer_kind`, `group_too_deep`.

### Template

- Ô chờ là layer (quyết định 10): `slot` nằm trên layer, `aspect` của ô = `frame.aspect`. Áp media: clip nội dung `fit: cover` lấp khung, không cần tính placement/crop (`fill_placement` [template_apply.rs:154](../../crates/gpufx-editor/src/template_apply.rs#L154), `slot_crop` [template_apply.rs:173](../../crates/gpufx-editor/src/template_apply.rs#L173) bỏ).
- Lưu template (`template_project` [template_save.rs:125](../../crates/gpufx-editor/src/template_save.rs#L125), `slot_choices` [template_save.rs:61](../../crates/gpufx-editor/src/template_save.rs#L61)): chọn layer làm ô thay vì clip. Nhiều layer cùng `index` dùng chung media như hiện nay. Khung chờ vẽ theo khung layer ([template_save.rs:314](../../crates/gpufx-editor/src/template_save.rs#L314), `slot_overlay.rs`).
- Cập nhật [spec-template-vi.md](spec-template-vi.md) mục "Ô chờ". Template đã làm trên version 1 phải làm lại (quyết định 8).
- Đã làm ở giai đoạn 7; luật trong code ghi ở [TemplateRules-vi.md](../designs/TemplateRules-vi.md).

### Test

- Engine: test đọc/ghi version 2, từ chối version 1 với thông báo rõ; test toán đặt khung (cover/contain, xoay, nhóm lồng), đường nhanh cho kết quả giống đường đầy đủ; censor/adjustment không ra ngoài nhóm; transition trong khung.
- Editor: test thao tác nhóm/bỏ nhóm giữ nguyên ảnh; undo; inspector đúng tab; i18n cho `Message` mới (`en.json`, `vi.json`).
- MCP: round-trip tool layer; test cũ của compound xoá.
- Test ảnh (golden) cho bố cục cơ bản trên D3D12.

## Quyết định bổ sung (user chốt 2026-12-13)

Các chỗ spec chưa rõ, tìm ra khi khảo sát code trước lúc làm (user chốt 2026-12-13):

1. Layer mới: video/ảnh nền khung bằng khung cha, `fit: contain` (giữ như `placement: None` hiện nay); sticker/ảnh chèn khung theo tỉ lệ nguồn, rộng vừa khung cha.
2. `frame.aspect` là `Option`: trống = theo khung cha (đổi khung xuất không méo layer nền); kéo tay mới ghi số.
3. Phụ đề: một layer `subtitle` chứa nhiều clip (câu), cho phép khoảng trống (trong suốt).
4. Kiểm duyệt khuôn mặt tự động (`add_face_censors`) tự bọc nhóm {video, các censor}, nhóm bằng khung xuất.
5. Vùng censor = khung layer; bỏ `CensorContent.aspect`, `points` đo theo khung. Layer chứa censor/adjustment dùng kind `sticker`.
6. Animation vào/ra của clip đo theo khung layer; chữ thì khung nới theo animation, video/sticker thì bị cắt.
7. Giữ follow/lock phối cảnh (`perspective`): bẻ canvas khung layer theo homography.
8. Follow tham chiếu `ref_layer: LayerId` + `ref_clip: index`; lock lấy clip đang hiện tại thời điểm đó, không có clip dùng nguồn tracking thì báo lỗi.
9. `EffectRegion` và toạ độ tham số effect của clip đo trên nội dung clip sau fit (đi theo pan/zoom).
10. Bỏ nhóm: cộng dồn opacity vào con; chuyển động/cắt khung/effect của nhóm không gộp được vào con thì từ chối kèm thông báo rõ.
11. Layer một clip: kéo mép khối là kéo clip (dài ra theo phần nguồn còn dư).
12. Clip dài ra (hold, speed): ripple các layer phía sau trên cùng track như hiện nay.
13. Cắt theo cảnh / xếp theo nhịp tách thành **layer** (mỗi phần chép khung và chuyển động).
14. Tiếng của video trong nhóm có phát; `hidden` của track hoặc nhóm cha thì tắt tiếng; opacity layer không ảnh hưởng tiếng.
15. `AudioTrack`: `clips`, `locked`, `muted`, `name` (thêm transitions nếu code đang có crossfade âm thanh).
16. Ô chờ audio của template giữ `slot` ở clip trên `audio_tracks`; ô hình ở layer. Bỏ `ClipSlot.aspect` (trùng `frame.aspect`).
17. Template mẫu trong submodule `external/GpufxVideoEditor-Assets`: sửa trên nhánh local của submodule, không push.
18. Git: nhánh `feat/layer-model` từ master; mỗi giai đoạn một nhánh con, push nhánh phụ, không đụng master.
19. Giữa các giai đoạn app được phép chạy sai, chỉ cần build và test xanh; test cũ không còn đúng thì `#[ignore]` kèm lý do và ghi backlog, giai đoạn sau bật lại.
20. MCP/agent: track lồng đánh địa chỉ `{parent: layer_id | null, index}`; transition giữa layer dùng `after_layer: LayerId`, giữa clip dùng `after: {layer, clip}` (clip đứng trước transition), như code và [McpRules-vi.md](../designs/McpRules-vi.md).
21. Layer bản đầu chưa có `hidden`/`locked` riêng; dùng track hoặc track con.
22. Dán thuộc tính: thêm nhóm "Chuyển động layer" (motion, frame, effect layer) dán giữa các layer; nhóm Transform của clip thành `ClipContent`; mục bị bỏ qua thì báo rõ.
23. Layer chữ `auto_size`: khung theo hộp lớn nhất của mọi clip trong layer, cố định suốt layer.
24. Phụ đề: khung rộng bằng khung xuất, cao đủ `max_lines`, `y` lấy từ `anchor_y` của style. Thay bằng (user chốt 2026-12-19): layer phụ đề bật nội dung đẩy khung, khung bọc câu lớn nhất, neo giữa, `y` từ `anchor_y`; câu ngắn nằm trong khung theo điểm neo.
25. Layer có `opacity` tĩnh; tham số effect của layer có keyframe, thời gian từ đầu layer.

## Kế hoạch theo giai đoạn

Mỗi giai đoạn build và test xanh trước khi sang giai đoạn sau; mỗi giai đoạn một nhánh tách từ nhánh giai đoạn trước.

| # | Việc | Phụ thuộc | Song song được với |
|---|---|---|---|
| 1 | Engine: kiểu `Layer`, `LayerFrame`, `LayerMotion`, `ClipContent`, `audio_tracks`, version 2, `validate`, serde; bỏ compound. Editor/MCP sửa tối thiểu cho biên dịch (ánh xạ tạm). | — | — |
| 2 | Engine: lịch + render (canvas khung, đường nhanh, nhóm, censor/adjustment cục bộ, transition trong khung) + compositor D3D12. | 1 | 3 |
| 3 | Engine: `edit.rs` (layer ops, nhóm, keyframe hai họ, follow/path lên layer, Ken Burns/reframe sang nội dung). | 1 | 2 |
| 4 | Editor: timeline (header chọn được, nhóm thu gọn, vùng âm thanh). | 3 | 5, 6 |
| 5 | Editor: inspector (tab Layer/Nội dung) + overlay player. | 2, 3 | 4, 6 |
| 6 | MCP tools + `spec-mcp-server-vi.md`. | 3 | 4, 5 |
| 7 | Template (lưu/áp theo layer) + `spec-template-vi.md`; làm lại template mẫu. | 3, 5 | — |
| 8 | Dọn: xoá code chết, test golden, tài liệu plan. | tất cả | — |

Giai đoạn 2 và 3 chạy song song trên hai nhánh từ giai đoạn 1; 4, 5, 6 chạy song song sau khi 3 (và 2 với 5) xong, merge lần lượt.

### Giai đoạn 9: sửa trực tiếp trên layer

Mục tiêu (backlog "[Cao] Mô hình layer" mục 1, 2): mọi lệnh sửa của editor và MCP chạy thẳng trên `LayerProject` qua `crates/engine/src/layer_edit.rs`, rồi bỏ đường ghi ngược `LayerProject::apply_flat`, `LayerProject::from_flat`, `ClipOrigin`/`TrackOrigin`, và gộp `ClipContent` vào `Clip` nếu được.

Khảo sát (2026-12-19, nhánh `feat/layer-edit-direct`):

- Đường ghi ngược: `DocHistory::apply`, `preview`, `apply_then`, `commit_view`, `rewrite_all` (`crates/gpufx-editor/src/layer_doc.rs`), `clip_attrs::paste` (`crates/gpufx-editor/src/clip_attrs.rs`) và `Project::layer_project` của khung nhìn đã sửa (lưu template, đổi nguồn tương đối).
- `from_flat` chỉ còn chạy cho project dựng trong bộ nhớ không có gốc layer: thực tế là `Project::from_flat_json` của test (khoảng 90 chỗ trong engine, editor, d3d12-backend).
- Editor và MCP gọi khoảng 60 lệnh phẳng khác nhau của `crates/engine/src/edit.rs` qua `EditorState::run`, `live_edit`, `apply_agent_command` (nhiều nhất: `set_lock`, `set_follow`, `set_effect_region`, `set_track_sample`, `set_keyframe`, `set_matte`, `set_beats`, audio, chữ/phụ đề, transition, marker, speed/reverse/freeze, track).

Cách làm: mỗi lệnh phẳng đổi sang lệnh `layer_edit` (thêm lệnh còn thiếu), địa chỉ clip phẳng đổi sang layer qua `ClipOrigin` của khung nhìn ngay ở chỗ gọi (`EditorState::layer_of`, `agent::run::layer_key`), chạy bằng `run_layers`/`apply_agent_layers`. Khung nhìn phẳng ở lại làm hình chiếu CHỈ ĐỌC (hàng timeline, inspector đọc, trộn âm thanh) cho tới khi các chỗ đọc đó chuyển hết; vì vậy `ClipOrigin`/`TrackOrigin` còn cần để đổi hàng/clip của khung nhìn sang layer và chỉ bỏ được cùng khung nhìn. (tạm, chờ user duyệt)

Thứ tự nhóm, mỗi nhóm một commit build/test xanh:

1. Lock và xếp theo nhịp (backlog mục 2): `set_layer_lock` (thêm kiểm motion track như `Project::lock_problem`), `arrange_layers_on_beats` (quyết định 13).
2. Thời gian: kéo/trim/tách/tốc độ/đảo/đóng băng clip.
3. Trường clip trong inspector (nguồn, âm lượng, fade, effect, region, matte, censor, keyframe).
4. Chữ/phụ đề, transition, template, marker và track.
5. MCP còn lại; bỏ `DocHistory::apply`/`preview`/`apply_then`, `apply_flat`, `rewrite_all` theo khung nhìn.
6. Viết lại test `from_flat_json` theo layer, bỏ `from_flat`; bỏ khung nhìn và `ClipOrigin`/`TrackOrigin` khi chỗ đọc đã chuyển; gộp `ClipContent` vào `Clip` (đổi định dạng thì tăng `SUPPORTED_VERSION`, sửa file mẫu ở submodule Assets).

Tiến độ (2026-12-19): nhóm 1 xong; nhóm 2 (thời gian) và phần lớn nhóm 3, 4 (chữ, placement, keyframe, censor, path, follow, bake lock, Ken Burns, auto reframe, kiểu phụ đề) chạy qua `change_clip_flat` mở rộng: clip của layer đặt ở thời gian project giữa các clip trần thay cho layer khác cùng track, chỗ đặt ghi lên layer bằng `write_place`, layer một clip đi theo clip. Đợt 3 (2026-12-19): bake follow (`layer_render::follow_pose`), thêm clip/chữ/censor/censor bám/adjustment (`layer_edit::add_flat_clip`), thêm/xoá/ẩn hàng, cỡ khung xuất/fps chạy thẳng trên layer. Đợt 4 (2026-12-19): phụ đề (`add_subtitle_layer`, `add_subtitle_cues`), face censor (`add_flat_censor_group`), transition (`transition_command`), marker/nhịp/motion track/mẫu (`change_extras_flat`), dán thuộc tính, dời đường dẫn trong mọi bước undo, đổi nguồn và ô chờ của template. Đợt 5 (2026-12-19): `set_track_smooth`, xoá motion track (`layer_edit::set_track_smooth`/`remove_motion_track`), xếp nhịp trên track âm thanh (`change_audio_clip_flat`); không còn lệnh editor/MCP nào ghi ngược qua khung nhìn phẳng, `apply_command`/`run`/`live_edit`/`apply_agent_command`/`DocHistory::apply` chỉ còn trong test. Đợt 6 (2026-12-19, nhánh `feat/layer-edit-final`): kéo giữ xem trước trên `LayerProject` (`DocHistory::commit_layers`), bỏ `DocHistory::preview`/`commit_view`/`apply` và các lối vào phẳng chỉ còn cho test; project dựng trong bộ nhớ của editor là `LayerProject`. Còn lại (nhóm 5-6: `apply_flat`, `from_flat` chỉ còn cho test, cần viết lại khoảng 104 test dựng/sửa project phẳng; `ClipOrigin`/`TrackOrigin`; gộp `ClipContent`) ghi ở backlog mục 1.

## Câu hỏi còn mở

### Lựa chọn tạm chờ user duyệt (gom mọi giai đoạn)

Danh sách DUY NHẤT các lựa chọn tạm của giai đoạn 1-8 (user ngủ, agent tự chọn phương án đơn giản nhất khớp spec). Mỗi dòng trỏ tới luật hoặc code thực thi; duyệt xong thì đổi thành "(user chốt <ngày>)" ở file luật và xoá dòng ở đây.

Mô hình dữ liệu, file:

- Kiểu layer ở `engine::layer` (`LayerProject`); `engine::Project` còn là khung nhìn phẳng cho editor/trộn âm thanh, chỗ chuyển duy nhất `Project::layer_project` ([project.rs:1820](../../crates/engine/src/project.rs#L1820), [LayerRules-vi.md:86](../designs/LayerRules-vi.md#L86)). (tạm, chờ user duyệt)
- `ClipContent` nằm cạnh clip trong `LayerClip { clip, content }` (serde flatten), chưa gộp vào `Clip` vì `Clip` còn dùng chung với khung nhìn phẳng ([layer.rs:280](../../crates/engine/src/layer.rs#L280)). (tạm, chờ user duyệt)
- Opacity tĩnh của clip ở `ClipContent.opacity`, của layer ở `LayerMotion.opacity` ([LayerRules-vi.md:35](../designs/LayerRules-vi.md#L35)). (tạm, chờ user duyệt)
- Mặc định trong file: `auto_size` false, `fit` `cover`; editor đặt `contain` cho layer video mới, bật `auto_size` cho layer chữ ([LayerRules-vi.md:35](../designs/LayerRules-vi.md#L35)). (tạm, chờ user duyệt)
- `ContentCrop` ghi `left/top/right/bottom` trong 0..1 của nguồn ([LayerRules-vi.md:35](../designs/LayerRules-vi.md#L35)). (tạm, chờ user duyệt)
- `CensorContent.aspect` không ghi vào file, chỉ còn trong bộ nhớ làm bản phản chiếu `frame.aspect` cho khung nhìn phẳng; censor `aspect` trống hiện 16:9 ([LayerRules-vi.md:131](../designs/LayerRules-vi.md#L131)). (tạm, chờ user duyệt)

Render:

- Thứ tự biến đổi khung: scale, skew, xoay quanh tâm xoay; path cộng/nhân vào giá trị tĩnh ([LayerRules-vi.md:68](../designs/LayerRules-vi.md#L68)). (tạm, chờ user duyệt)
- Lock trên nhóm bị từ chối (nhóm không có clip để đọc vật thể) ([LayerRules-vi.md:76](../designs/LayerRules-vi.md#L76)). (tạm, chờ user duyệt)
- Hộp chữ `auto_size` đo theo chiều cao khung cha, font của clip (font gói/tệp tương đối đo bằng font mặc định), animation chỉ tính độ phình; không có hàm đo thì khung bằng khung cha ([LayerRules-vi.md:77](../designs/LayerRules-vi.md#L77)). (tạm, chờ user duyệt)
- Đổi điểm neo bù X/Y theo scale/xoay/skew tại từng keyframe (thêm keyframe X/Y ở thời điểm của chúng, giữa hai keyframe có thể lệch chút), path xoay/scale/skew thì từ chối; nội dung đẩy khung của video/sticker không tính `pan` và animation chỉ dời, `fit` bị bỏ qua (vẽ như contain); tỉ lệ nguồn đo theo từng project (render bằng compositor, editor/MCP bằng đường dẫn project), đo không được thì render báo lỗi và inspector cảnh báo; nhóm chưa bật được nội dung đẩy khung; ô "Rộng" của video/sticker đang bật không tắt tuỳ chọn ([LayerRules-vi.md](../designs/LayerRules-vi.md) mục "Khung, chuyển động, nội dung"). (tạm, chờ user duyệt)
- Khung lật vẽ như gương; khung dẹt không vẽ gì; layer censor/adjustment không nhận transition ([LayerRules-vi.md:85](../designs/LayerRules-vi.md#L85)). (tạm, chờ user duyệt)
- Chữ raster sắc theo bề rộng lớn nhất trên khung xuất, chưa tính hệ số scale của path ([LayerRules-vi.md:79](../designs/LayerRules-vi.md#L79)). (tạm, chờ user duyệt)
- Cỡ canvas theo cỡ lớn nhất khung hiện trên khung xuất: không nhỏ hơn khung xuất, tối đa 2 lần mỗi chiều, làm tròn theo bước 1/8 cạnh khung xuất, kẹp theo cạnh ảnh lớn nhất GPU làm được ([LayerRules-vi.md:76](../designs/LayerRules-vi.md#L76)). (tạm, chờ user duyệt)
- Tham số effect đo bằng pixel (mô tả manifest chứa "pixels") nhân theo tỉ lệ canvas/khung xuất trên canvas lớn hơn khung xuất ([LayerRules-vi.md:77](../designs/LayerRules-vi.md#L77)). (tạm, chờ user duyệt)
- Ảnh trong suốt của cỡ khác khung xuất: giữ tối đa 2, rảnh 120 khung thì trả pool ([LayerRules-vi.md:78](../designs/LayerRules-vi.md#L78)). (tạm, chờ user duyệt)

Thao tác sửa (engine):

- Trim/tách/đổi speed clip trong layer chạy lại thao tác phẳng (`edit::trim_start`, `split_clip`, `set_speed`) trên project phẳng một track để giữ luật fade/hold/karaoke ([LayerRules-vi.md:52](../designs/LayerRules-vi.md#L52)). (tạm, chờ user duyệt)
- Thao tác chạm transition giữa hai layer bị từ chối, không tự xoá transition ([LayerRules-vi.md:59](../designs/LayerRules-vi.md#L59)). (tạm, chờ user duyệt)
- Gom nhóm từ chối khi layer không gom ở track giữa chồng thời gian với layer được gom ở track cao hơn (`GroupRestacks`); bỏ nhóm giữ `hidden` của track nhóm cho các track con; tách layer để `slot` ở bên trái; nhóm tự nới (ripple) để chứa layer con dài ra/dời quá đuôi, validate bắt layer con nằm trong nhóm và transition nối hai layer/clip chạm nhau; trim nhóm xét transition giữa layer con ([LayerRules-vi.md:24](../designs/LayerRules-vi.md#L24)). (tạm, chờ user duyệt)
- Gom nhóm đặt nhóm lên track thấp nhất của các layer được gom; bỏ nhóm chèn mỗi track con thành track mới ngay trên track của nhóm ([layer_edit.rs:1170](../../crates/engine/src/layer_edit.rs#L1170), [layer_edit.rs:1222](../../crates/engine/src/layer_edit.rs#L1222)). (tạm, chờ user duyệt)
- Bake follow nhận `pose(t)` từ bên gọi; Ken Burns/auto reframe lấy tỉ lệ khung = `frame.aspect`, trống thì tỉ lệ khung xuất (chưa tính khung nhóm cha) ([LayerRules-vi.md:57](../designs/LayerRules-vi.md#L57)). (tạm, chờ user duyệt)
- Layer sticker mới: khung rộng bằng khung cha (`width: 1`) với tỉ lệ nguồn ([LayerRules-vi.md:46](../designs/LayerRules-vi.md#L46)). (tạm, chờ user duyệt)

Khung nhìn phẳng (cầu nối editor):

- `to_flat` không từ chối; track con của nhóm thừa hưởng `hidden`/`locked` ([LayerRules-vi.md:87](../designs/LayerRules-vi.md#L87)). (tạm, chờ user duyệt)
- `from_flat` (chỉ còn là đường lui khi `apply_flat` từ chối) bọc track tới censor/adjustment cao nhất vào nhóm bằng khung xuất; tâm y giả định nguồn cùng tỉ lệ khung xuất ([LayerRules-vi.md:88](../designs/LayerRules-vi.md#L88), [LayerRules-vi.md:130](../designs/LayerRules-vi.md#L130)). (tạm, chờ user duyệt)
- Editor giữ `LayerProject` trong undo, sửa khung nhìn ghi ngược qua `apply_flat` ([LayerRules-vi.md:96](../designs/LayerRules-vi.md#L96)); đổi chỗ đặt của clip ghi vào chuyển động layer chứa nó ([LayerRules-vi.md:98](../designs/LayerRules-vi.md#L98)). (tạm, chờ user duyệt)
- Câu phụ đề không có chỗ đặt riêng: sửa placement một câu không được ghi ([LayerRules-vi.md:100](../designs/LayerRules-vi.md#L100)). (tạm, chờ user duyệt)
- Track rỗng nhớ kiểu/vị trí chỉ trong phiên (`ViewHint`), mở lại thành track video ([LayerRules-vi.md:102](../designs/LayerRules-vi.md#L102)). (tạm, chờ user duyệt)
- Số trong khung nhìn bỏ sai số làm tròn của lần đổi qua lại ([LayerRules-vi.md:103](../designs/LayerRules-vi.md#L103)). (tạm, chờ user duyệt)

Timeline:

- Hàng vẫn là track của khung nhìn phẳng, thứ tự theo cây layer; vùng âm thanh là các hàng cuối, cuộn chung (không ghim); track chưa có trong cây đứng ngay trên vùng âm thanh ([TimelineRules-vi.md:39](../designs/TimelineRules-vi.md#L39), [TimelineRules-vi.md:40](../designs/TimelineRules-vi.md#L40)). (tạm, chờ user duyệt)
- Thu gọn nhóm lưu trong project nhưng không là bước undo ([TimelineRules-vi.md:25](../designs/TimelineRules-vi.md#L25)). (tạm, chờ user duyệt)
- Thanh trên 5 điểm ảnh của khối là thao tác layer, mép 6 điểm ảnh là trim, thân khối là clip, khối nhóm bấm đâu cũng là nhóm; có layer chọn thì S tách layer, Delete xoá layer ([TimelineRules-vi.md:7](../designs/TimelineRules-vi.md#L7)). (tạm, chờ user duyệt)
- Thả media vào thân khối: clip ở chỗ trống gần nhất của hàng, layer dài ra theo ([TimelineRules-vi.md:42](../designs/TimelineRules-vi.md#L42)). (tạm, chờ user duyệt)
- Kéo clip ra khỏi layer nhiều clip: thành layer riêng mang khung và chuyển động tĩnh, không mang keyframe/path/follow/lock; các kéo/trim clip khác vẫn qua khung nhìn phẳng ([TimelineRules-vi.md:20](../designs/TimelineRules-vi.md#L20)). (tạm, chờ user duyệt)

Inspector:

- Chọn layer là trạng thái riêng, loại trừ chọn clip; Ctrl + bấm chọn nhiều thì inspector/overlay không hiện layer nào; Nhóm của tab Layer và timeline cùng gọi `group_selected` ([layers.rs:33](../../crates/gpufx-editor/src/editor/layers.rs#L33), [editor_layers.rs:124](../../crates/gpufx-editor/src/editor_layers.rs#L124)). (tạm, chờ user duyệt)
- Effect của layer: menu thêm từ catalog, thẻ tham số + keyframe như effect clip, Lên/Xuống ([LayerRules-vi.md:111](../designs/LayerRules-vi.md#L111)). (tạm, chờ user duyệt)
- Bám trên tab Layer: chọn motion track, neo ở playhead, chỉ vị trí; scale/xoay/phối cảnh của follow chưa có điều khiển ([LayerRules-vi.md:113](../designs/LayerRules-vi.md#L113)). (tạm, chờ user duyệt)
- Tab Nội dung hiện cho mọi clip có layer (kể cả chữ) ([LayerRules-vi.md:114](../designs/LayerRules-vi.md#L114)). (tạm, chờ user duyệt)
- Dán thuộc tính trên layer: nhóm Animation chỉ còn vào/ra/lặp; dòng trạng thái liệt kê 4 mục bỏ qua rồi "+n" ([LayerRules-vi.md:117](../designs/LayerRules-vi.md#L117)). (tạm, chờ user duyệt)

Overlay player:

- Tay xoay đọc cỡ khung cha một lần khi bắt đầu kéo; không xoay được (layer không còn, nhóm cha dẹt) thì báo lý do trên thanh trạng thái ([LayerRules-vi.md:141](../designs/LayerRules-vi.md#L141)). (tạm, chờ user duyệt)
- Khung tính follow/lock, kéo vẫn sửa chuyển động gốc ([LayerRules-vi.md:123](../designs/LayerRules-vi.md#L123)). (tạm, chờ user duyệt)
- Lăn chuột zoom nội dung mỗi nấc 1.1 lần, mỗi nấc một bước undo; phần bị cắt chỉ tô mờ; pan/zoom bỏ qua clip chữ ([LayerRules-vi.md:125](../designs/LayerRules-vi.md#L125)). (tạm, chờ user duyệt)
- Overlay tracking của clip trong layer lock theo chính motion track đang sửa: bỏ lock của layer khỏi phép tính ([LayerRules-vi.md:126](../designs/LayerRules-vi.md#L126)). (tạm, chờ user duyệt)

MCP:

- Kết quả MCP trả `track` theo `{parent, index}`/`{audio_track}`, `removed_transitions` theo `after: {layer, clip}`; địa chỉ trộn hai dạng bị từ chối ([McpRules-vi.md:11](../designs/McpRules-vi.md#L11)). (tạm, chờ user duyệt)
- Bỏ chọn "tỉ lệ theo khung cha" giữ tỉ lệ thật của khung cha (nhóm), không lấy tỉ lệ khung xuất. (tạm, chờ user duyệt)
- Clip âm thanh `{audio_track, clip}`; giữ `track_add` cho track hình rỗng bên cạnh `audio_track_add` ([McpRules-vi.md:8](../designs/McpRules-vi.md#L8), [McpRules-vi.md:17](../designs/McpRules-vi.md#L17)). (tạm, chờ user duyệt)
- `clip_set_path`/`clip_follow_set`/`clip_lock_set`/`track_bake_keyframes` tác động layer chứa clip ([McpRules-vi.md:21](../designs/McpRules-vi.md#L21)). (tạm, chờ user duyệt)
- `layer_effect_*`: keyframe tham số không kiểm tên tham số có trong gói ([McpRules-vi.md:22](../designs/McpRules-vi.md#L22)). (tạm, chờ user duyệt)
- Tên các mã lỗi thêm (`group_refused`, `transition_in_the_way`, `outside_layer`, `no_pose`, `layer_view_refused`) ([McpRules-vi.md:28](../designs/McpRules-vi.md#L28)). (tạm, chờ user duyệt)

Template:

- Ô hình/chữ chỉ cho layer một clip; layer nhiều clip và nhóm không làm ô được ([TemplateRules-vi.md:21](../designs/TemplateRules-vi.md#L21)). (tạm, chờ user duyệt)
- Áp media chỉ đổi nguồn và đặt `fit: cover`, giữ pan/zoom/xoay/crop nội dung của template ([TemplateRules-vi.md:43](../designs/TemplateRules-vi.md#L43)). (tạm, chờ user duyệt)
- Hộp thoại "Lưu làm template" và `slot_choices` đọc khung nhìn phẳng, slot ghi lên layer qua `apply_flat` ([TemplateRules-vi.md:16](../designs/TemplateRules-vi.md#L16)). (tạm, chờ user duyệt)
- `Project::layer_project` của khung nhìn đã sửa đi qua `apply_flat`; bị từ chối thì là lỗi, không rơi về `from_flat` ([TemplateRules-vi.md:34](../designs/TemplateRules-vi.md#L34)). (tạm, chờ user duyệt)
- MCP `template_save` nhận `slots: [{layer, index?, label?} | {audio_track, clip, index?, label?}]`, lẫn hai dạng là `invalid_params` ([TemplateRules-vi.md:21](../designs/TemplateRules-vi.md#L21)). (tạm, chờ user duyệt)
- Khung chờ ở ảnh xem trước của gói tô hộp đứng thẳng bao quanh khung layer; template mẫu gom cảnh/collage/adjustment vào một nhóm bằng khung xuất ([TemplateRules-vi.md:36](../designs/TemplateRules-vi.md#L36)). (tạm, chờ user duyệt)
