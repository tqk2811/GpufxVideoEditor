# Mô hình layer

Ghi thiết kế chuyển project từ "track chứa clip, mỗi clip tự di chuyển" sang **mô hình layer**: layer sở hữu khung và mọi chuyển động, clip chỉ là nội dung trong khung. Người đọc: người phát triển editor và agent code. Liên quan: [plan-video-editor-vi.md](plan-video-editor-vi.md), [spec-template-vi.md](spec-template-vi.md), [spec-mcp-server-vi.md](spec-mcp-server-vi.md). Code thắng tài liệu: thấy lệch thì sửa tài liệu theo code hoặc ghi backlog.

Tài liệu viết trên nhánh `feat/layer-model`, tách từ `feat/templates` ở commit `ce6dc24`. Mọi link code trỏ vào code ở commit đó (trước khi đổi mô hình).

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

Mọi toạ độ trong project dùng **hệ chuẩn hoá -1..1, gốc ở tâm** (user chốt 2026-12-12):

- `(0, 0)` là tâm của hình chiếu tới (khung cha với vị trí layer, khung layer với tâm xoay và pan, nguồn với crop/censor/tracking). `x = -1` là cạnh trái, `x = 1` cạnh phải; `y = -1` cạnh trên, `y = 1` cạnh dưới (y hướng xuống, cùng chiều màn hình và chiều xoay kim đồng hồ).
- Mỗi trục chuẩn hoá theo cạnh của chính nó, nên trên khung không vuông một đơn vị x và một đơn vị y dài khác nhau tính bằng pixel (như UV); phép xoay đổi sang pixel trước khi quay để hình không méo.
- Áp cho: vị trí và độ dời layer (`x`, `y`, path `x`/`y`), tâm xoay (`anchor`, `anchor_x`/`anchor_y`), `pan` nội dung, `crop` nguồn, điểm censor, hộp/điểm tracking, toạ độ trong tham số effect kiểu `point` (xem dưới: lưu trong project theo -1..1, đổi sang UV khi vào shader), toạ độ của MCP và template. Code cũ dùng 0..1 từ góc trên trái thì đổi hết (không tương thích ngược, quyết định 8).
- **Không áp** (giữ đơn vị riêng): những gì tính theo pixel (cỡ canvas, cỡ xuất, cỡ chữ, độ dày nét, bán kính blur tính bằng pixel), góc (độ), thời gian (giây/tick, `p` 0..1), hệ số (`scale`, `zoom`, `opacity`).
- **Shader theo quy ước GPU** (user chốt 2026-12-12): WGSL giữ UV 0..1 (gốc góc trên trái) khi lấy mẫu texture, NDC -1..1 cho đỉnh; không viết lại shader nào. `gpufx-core` dùng chung với filter FFmpeg nên tham số gõ trên dòng lệnh FFmpeg cũng giữ 0..1.
  - Đổi ở ranh giới: editor/engine đổi toạ độ project sang UV `uv = (u + 1) / 2` ngay trước khi đưa vào uniform; đọc ngược (overlay kéo điểm, MCP trả về) dùng `u = 2·uv - 1`.
  - Manifest phân biệt tham số **điểm** với vectơ: thêm kiểu `"type": "point"` (giá trị lưu trong gói vẫn là UV 0..1 theo quy ước GPU, mặc định `[0.5, 0.5]`); chỉ `point` được đổi hệ và được kéo trực tiếp trên khung hình. `vec2` (`direction`, `size`…) giữ nguyên, không đổi hệ.
  - Việc kèm theo: schema manifest trong `gpufx-core` nhận `point`; đổi `vec2` → `point` ở các tham số điểm (`center`, `anchor`, `pivot`, `p0`/`p1`… khoảng 31+ gói trong `FFmpegGpuFilter/packages`, và gói repo CapCut). Sửa repo FFmpegGpuFilter thì báo session bên đó trước.
- **Độ dài** (kích thước, không phải toạ độ) như `frame.width`, `padding` vẫn là tỉ lệ so với khung cha: `width: 1` = bằng khung cha (tức trải từ -1 tới 1).

## Mô hình dữ liệu

### Project

- `version` tăng lên 2; bộ đọc chỉ nhận 2, gặp 1 thì báo lỗi rõ "project cũ, không hỗ trợ" (quyết định 8, 9). Không có đường chuyển đổi.
- `tracks: Vec<Track>` phần hình; thứ tự: phần tử đầu là track dưới cùng (giữ quy ước hiện tại). `Track` gồm `layers: Vec<Layer>` (sắp theo `start`, không chồng nhau), `transitions` giữa hai layer kề nhau, `locked`, `hidden`, `name`. Track không có `kind`: mọi loại layer đặt chung được.
- `audio_tracks: Vec<AudioTrack>` cho vùng âm thanh (quyết định 7). Clip video trên layer vẫn phát tiếng của nó.
- `compounds` bị xoá (quyết định 4), cùng `COMPOUND_SOURCE_PREFIX` ([project.rs:72](../../crates/engine/src/project.rs#L72)).

### Layer

| Trường | Ý nghĩa |
|---|---|
| `id` | Số định danh bền của layer trong project (dùng cho chọn, undo, MCP, template), không đổi khi sắp xếp lại. |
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
- **Zoom của layer áp sau kích thước gốc**: khung và nội dung cùng to/nhỏ theo một tỉ lệ, nên zoom không bao giờ làm khung cắt chữ. Đổi cỡ chữ là sửa nội dung (kích thước gốc tính lại); zoom layer chỉ phóng to khi hiển thị. Chữ được vẽ ở độ phân giải cuối cùng trên khung xuất (zoom 200% thì vẽ cỡ chữ gấp đôi thật), không phóng ảnh chữ nhỏ lên, để không mờ (user chốt 2026-12-12).
- Layer phụ đề: rộng bằng khung xuất, cao vừa dải chữ ở đáy, không nhảy kích thước theo từng câu (user chốt 2026-12-12).
- `clip_content: bool` luôn true trong bản đầu (không có tuỳ chọn tắt cắt); giữ ý nghĩa cắt cho rõ ràng.

### LayerMotion

- Tĩnh: `x`, `y` (tâm khung trong hệ -1..1 của khung cha; `0, 0` = giữa), `scale`, `rotation` (độ, chiều kim đồng hồ), `skew_x`, `skew_y` (độ kéo xiên khung thành hình bình hành, mặc định 0; user chốt 2026-12-12), `anchor` (điểm xoay trong hệ -1..1 của khung layer, mặc định `0, 0` = tâm).
- `keyframes: BTreeMap<LayerProperty, Vec<Keyframe>>` với `LayerProperty = X | Y | Scale | Rotation | SkewX | SkewY | Opacity`; dùng lại `Keyframe`, `sample_keyframes`, `upsert_keyframe` ([keyframe.rs:66](../../crates/engine/src/keyframe.rs#L66), [keyframe.rs:76](../../crates/engine/src/keyframe.rs#L76), [keyframe.rs:126](../../crates/engine/src/keyframe.rs#L126)). Thời gian keyframe tính từ đầu layer (user chốt 2026-12-12).
- `path: Option<MotionPath>` ([motion_path.rs:35](../../crates/engine/src/motion_path.rs#L35)): biến `t` là giây từ đầu layer, `d` là `duration` của layer. Path là bộ **phương trình** theo `t`/`d`/`p` (biểu thức `gpufx-expr` như hiện nay) cho cả khung:
  - `x`, `y`: độ dời của khung (đơn vị hệ -1..1 của khung cha, 1 = nửa khung cha), cộng lên vị trí tĩnh/keyframe.
  - `rotation`: góc xoay theo phương trình, cộng lên `rotation` tĩnh/keyframe; có biến `dir` (hướng đi của path) như hiện nay.
  - `anchor_x`, `anchor_y` (mới): **tâm xoay theo phương trình riêng**, toạ độ tâm xoay trong hệ -1..1 của khung layer, **thay** `anchor` tĩnh khi có (rỗng = dùng `anchor` tĩnh); tâm xoay đổi theo thời gian mà khung không bị kéo dời (chỉ điểm quay đổi). Tâm xoay cũng áp cho scale và skew. (user chốt 2026-12-12)
  - `scale_x`, `scale_y` (mới): **kéo giãn theo phương trình**, hệ số nhân riêng cho chiều ngang/dọc của cả khung (rỗng = 1), nhân lên `scale` tĩnh/keyframe; hai hệ số khác nhau thì khung và nội dung méo theo (stretch ở cấp layer, khác `fit: stretch` của nội dung vốn chỉ ép nguồn vào khung). (user chốt 2026-12-12)
  - `skew_x`, `skew_y` (mới): **kéo xiên theo phương trình**, độ, cộng lên `skew_x`/`skew_y` tĩnh/keyframe. (user chốt 2026-12-12)
  - Biểu thức sai thì `validate` báo lỗi có layer id và tên trường (`PathField` thêm `AnchorX`/`AnchorY`/`ScaleX`/`ScaleY`/`SkewX`/`SkewY`); giá trị không hữu hạn tại một thời điểm thì render báo lỗi, không coi như 0 (quyết định 9).
- `follow: Option<Follow>`, `lock: Option<TrackLock>` ([tracking.rs:137](../../crates/engine/src/tracking.rs#L137), [tracking.rs:171](../../crates/engine/src/tracking.rs#L171)): cả khung bám vật thể. Vật thể được tracking trên nguồn của một clip (`TrackLink` [tracking.rs:109](../../crates/engine/src/tracking.rs#L109)), nên ánh xạ nguồn→thời gian project lấy qua clip đó.

### Nội dung clip (ClipContent)

Thay `placement` + `crop` + phần chuyển động trong `ClipMotion`:

| Trường | Ý nghĩa |
|---|---|
| `fit` | `cover` (lấp khung, cắt phần thừa — mặc định), `contain` (vừa khung, viền trong suốt), `stretch` (ép nguồn vào đúng khung, méo theo ngang/dọc; user chốt 2026-12-12). |
| `pan` | `[x, y]` vị trí tâm nội dung trong hệ -1..1 của khung (mặc định `0, 0`). |
| `zoom` | Nhân thêm trên kích thước `fit`. |
| `rotation` | Xoay nội dung trong khung. |
| `crop` | Hình chữ nhật trong nguồn (hệ -1..1 của nguồn, `left/top/right/bottom`, mặc định -1,-1,1,1) trước khi fit; thay `ClipCrop` đo trên hộp của `ce6dc24`. |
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
                     "content": { "fit": "cover", "zoom": 1.2, "pan": [0.1, 0] } } ],
        "transitions": []
      }
    ] },
    { "layers": [
      {
        "id": 2, "kind": "group", "name": "Che mặt", "collapsed": true, "start": 30000, "duration": 60000,
        "frame": { "width": 0.6, "aspect": 1.0 },
        "motion": { "x": 0, "y": -0.2, "keyframes": { "rotation": [ { "at": 0, "value": 0 }, { "at": 30000, "value": 15 } ] } },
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
        "motion": { "x": 0, "y": 0.7, "follow": null },
        "clips": [ { "source": "text", "start": 0, "duration": 30000, "text": { "content": "Xin chào" }, "animation": { "in": "fade" } } ]
      },
      {
        "id": 6, "kind": "text", "start": 30000, "duration": 30000,
        "frame": { "auto_size": true, "padding": 0.02 },
        "motion": { "x": 0, "y": -0.7 },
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
6. **Nhóm**: canvas nhóm cỡ khung nhóm; duyệt track con như ở cấp project với thời gian tính từ đầu nhóm; mỗi con vẽ như bước 1–5 nhưng "khung xuất" của con là khung nhóm; xong đặt canvas nhóm theo `LayerMotion` của nhóm. Đệ quy; giới hạn độ sâu (vd 8), vượt thì `validate` báo lỗi có đường dẫn layer.

Toán (một chiều, không xoay): khung có cỡ `Fw × Fh` pixel; nguồn `Sw × Sh` sau crop; `cover` cho hệ số `k = max(Fw/Sw, Fh/Sh) × zoom`; tâm nội dung ở pixel `((1 + pan.x)·Fw/2, (1 + pan.y)·Fh/2)`; toạ độ chuẩn `u` sang pixel `(1 + u)·F/2`. Đặt layer: pixel `p` của canvas sang khung xuất bằng `T(x,y) · T(anchor) · R(rotation) · K(skew_x, skew_y) · S(scale·scale_x, scale·scale_y) · T(-anchor)` với `rotation`, `anchor`, `skew`, `scale_x/y` đã tính phần phương trình tại thời điểm đó (`K` là ma trận kéo xiên); `stretch` dùng hệ số riêng `Fw/Sw`, `Fh/Sh` cho hai chiều. Có xoay thì ma trận đầy đủ như `place_rotated`.

**Đường nhanh** (tối ưu bên trong, không phải một kiểu khung): layer bằng đúng khung xuất, không chuyển động (scale 1, không xoay, không xiên, không keyframe/path/follow), không nằm trong nhóm có chuyển động → canvas khung chính là khung xuất, vẽ thẳng nội dung lên khung xuất như hiện nay, không cần ảnh trung gian. Đây là trường hợp phổ biến (video nền), phải giữ chi phí như `place` hiện tại ([compositor.rs:1609](../../crates/d3d12-backend/src/compositor.rs#L1609)).

Lỗi: mọi bước trả `RenderError` có layer id, clip và lý do; không được thay ảnh trống khi lỗi (quyết định 9). Compositor không hỗ trợ (backend thử nghiệm) thì báo lỗi như `censor` hiện nay ([render.rs:130](../../crates/engine/src/render.rs#L130)).

## Censor và adjustment (khác hiện nay)

- Hiện nay: clip adjustment sửa ảnh của **mọi** track bên dưới ([render.rs:578-590](../../crates/engine/src/render.rs#L578-L590)); censor cũng vậy ([render.rs:565-576](../../crates/engine/src/render.rs#L565-L576)).
- Mới: chỉ tác động nội dung layer chứa nó (quyết định 5). Một layer chỉ hiện một clip mỗi lúc, nên muốn che một video thì **đặt video và censor vào chung một nhóm**: nhóm { layer censor (trên), layer video (dưới) }. Censor chỉ che video đó, các layer ngoài nhóm không bị ảnh hưởng. Adjustment tương tự: nhóm { adjustment, các layer cần chỉnh }.
- Muốn chỉnh màu cả video: đặt mọi layer vào một nhóm bằng khung xuất và thêm layer adjustment trên cùng trong nhóm.
- Lệnh "Thêm censor" / "Thêm adjustment" trên UI và MCP: khi đang chọn một layer không phải nhóm, tự tạo nhóm bọc layer đó cùng layer censor/adjustment mới (một bước undo), để người dùng không phải tự dựng nhóm.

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

- `ClipKey { track, clip }` thành `ClipKey { layer: LayerId, clip }`; layer đánh địa chỉ bằng `id` bền, không bằng chỉ số (cây nhóm làm chỉ số không ổn định). Âm thanh: `AudioClipKey { track, clip }`.
- Thao tác mới: `add_layer(kind, parent)`, `move_layer(id, parent, index)`, `group_layers(ids)` / `ungroup(id)` (thay `make_compound` [edit.rs:1699](../../crates/engine/src/edit.rs#L1699) / `break_compound` [edit.rs:1767](../../crates/engine/src/edit.rs#L1767)), `set_layer_frame`, `set_layer_motion`, `set_layer_keyframe`, `set_layer_path`, `set_layer_follow`, `set_clip_content`, `set_content_keyframe`.
- `add_track` ([edit.rs:363](../../crates/engine/src/edit.rs#L363)) giữ cho track hình, thêm `add_audio_track`.
- Thao tác thời gian trên layer: `move_layer_time(id, start, track)` dời cả khối (clip, keyframe, path đi theo vì tính từ đầu layer); `trim_layer(id, edge, t)` cắt khối và **cắt luôn clip bên trong** theo, keyframe giữ nguyên thời điểm trên project (cắt mép trái thì trừ bù vào thời gian keyframe và clip); `split_layer(id, t)` tách thành hai layer, mỗi bên chép khung/chuyển động/effect và nhận phần clip, keyframe của mình (bên phải dời mốc). Trim/split clip bên trong layer không đổi `start`/`duration` của layer, trừ khi clip vượt ra ngoài thì layer nới theo.
- Thả media lên timeline: tạo layer mới bọc một clip, `duration` bằng clip. Thả nối vào sau layer có sẵn trên cùng track: tạo layer mới (không nhét vào layer cũ); muốn nhiều clip chung một khung thì thả vào trong khối layer (vùng giữa khối).
- Mỗi thao tác vẫn trả `Project` mới, một bước undo; lỗi qua `EditError` có layer id (quyết định 9). Gom nhóm phải giữ nguyên hình đang thấy (chuyển động của các con không đổi, nhóm mới bằng khung cha, không chuyển động).
- Chèn/kéo clip: clip chỉ vào layer có `kind` nhận nguồn (`accepts_source` [project.rs:191](../../crates/engine/src/project.rs#L191) giữ lại, bỏ nhánh Audio/compound). Thả media lên vùng trống tạo layer mới.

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
- Đổi: `clip_set_transform`, `keyframe_set`, `clip_set_path`, `clip_follow_set`, `clip_lock_set`, `clip_ken_burns`, `clip_auto_reframe` ([tools.rs:1352-1393](../../crates/gpufx-editor/src/mcp/tools.rs#L1352-L1393)); `track_add` ([tools.rs:1317](../../crates/gpufx-editor/src/mcp/tools.rs#L1317)) thành `layer_add` + `audio_track_add`; `adjustment_add`, `censor_add` ([tools.rs:1371-1372](../../crates/gpufx-editor/src/mcp/tools.rs#L1371-L1372)) nhận `layer` và tự bọc nhóm.
- Bỏ: `compound_make`, `compound_break` ([tools.rs:1369-1370](../../crates/gpufx-editor/src/mcp/tools.rs#L1369-L1370)).
- Địa chỉ clip trong tool: `{layer: <id>, clip: <index>}`; `project_get` trả cây layer.
- Cập nhật [spec-mcp-server-vi.md](spec-mcp-server-vi.md): bảng tool, bỏ mục `compound_make` và `compound_break`, thêm mục layer; mã lỗi mới `layer_not_found`, `wrong_layer_kind`, `group_too_deep`.

### Template

- Ô chờ là layer (quyết định 10): `slot` nằm trên layer, `aspect` của ô = `frame.aspect`. Áp media: clip nội dung `fit: cover` lấp khung, không cần tính placement/crop (`fill_placement` [template_apply.rs:154](../../crates/gpufx-editor/src/template_apply.rs#L154), `slot_crop` [template_apply.rs:173](../../crates/gpufx-editor/src/template_apply.rs#L173) bỏ).
- Lưu template (`template_project` [template_save.rs:125](../../crates/gpufx-editor/src/template_save.rs#L125), `slot_choices` [template_save.rs:61](../../crates/gpufx-editor/src/template_save.rs#L61)): chọn layer làm ô thay vì clip. Nhiều layer cùng `index` dùng chung media như hiện nay. Khung chờ vẽ theo khung layer ([template_save.rs:314](../../crates/gpufx-editor/src/template_save.rs#L314), `slot_overlay.rs`).
- Cập nhật [spec-template-vi.md](spec-template-vi.md) mục "Ô chờ". Template đã làm trên version 1 phải làm lại (quyết định 8).

### Test

- Engine: test đọc/ghi version 2, từ chối version 1 với thông báo rõ; test toán đặt khung (cover/contain, xoay, nhóm lồng), đường nhanh cho kết quả giống đường đầy đủ; censor/adjustment không ra ngoài nhóm; transition trong khung.
- Editor: test thao tác nhóm/bỏ nhóm giữ nguyên ảnh; undo; inspector đúng tab; i18n cho `Message` mới (`en.json`, `vi.json`).
- MCP: round-trip tool layer; test cũ của compound xoá.
- Test ảnh (golden) cho bố cục cơ bản trên D3D12.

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

## Câu hỏi còn mở

- Kéo một clip từ layer này sang layer khác: nội dung giữ `ClipContent`, nhưng hình sẽ nhảy vì khung khác; có cần bù để giữ vị trí trên màn hình không?
- Nhóm có `kind` lọc nguồn không, hay nhóm nhận mọi loại con?
