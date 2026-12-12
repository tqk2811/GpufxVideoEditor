# Luật nghiệp vụ mô hình layer

Nơi DUY NHẤT ghi luật nghiệp vụ về mô hình layer: cấu trúc project version 2 (track, layer, nhóm, khung, chuyển động, nội dung clip, track âm thanh), luật kiểm tra và cách đọc/ghi file. Người đọc: người phát triển editor và agent code. Thiết kế đầy đủ và lý do nằm ở [spec-layer-model-vi.md](../plans/spec-layer-model-vi.md); file này chỉ ghi luật đã có trong code. Code thắng tài liệu: thấy lệch thì sửa tài liệu theo code hoặc ghi backlog.

Trạng thái: giai đoạn 1 (kiểu dữ liệu, file, kiểm tra), giai đoạn 2 (lịch và render hình chạy thẳng trên `LayerProject`, mục "Render") và giai đoạn 3 (thao tác sửa trên `LayerProject`, mục "Thao tác sửa"). Editor, thao tác phẳng và trộn âm thanh vẫn chạy trên khung nhìn phẳng (mục "Ánh xạ tạm"); `Project::layer_project` là chỗ chuyển DUY NHẤT.

## File project

- File chỉ có version 2 (`SUPPORTED_VERSION`, [project.rs:20](../../crates/engine/src/project.rs#L20)); version 1 bị từ chối với thông báo rõ "định dạng cũ, không có chuyển đổi" ([project.rs:1715](../../crates/engine/src/project.rs#L1715)), không có migration (user chốt 2026-12-12).
- Đọc file: kiểm version, đọc `LayerProject`, chạy `validate_layers`, có lỗi thì từ chối cả file, liệt kê mọi lỗi ([layer.rs:877](../../crates/engine/src/layer.rs#L877)). Không bao giờ bỏ qua im lặng (user chốt 2026-12-12).
- Gốc file: `tracks` (track hình, phần tử đầu ở dưới cùng), `audio_tracks` riêng, `markers`, `beats`, `motion_tracks`, `template`; không còn `compounds` ([layer.rs:90](../../crates/engine/src/layer.rs#L90)) (user chốt 2026-12-12).

## Track, layer, nhóm

| Kiểu | Trường | Code |
|---|---|---|
| `Track` | `layers`, `transitions` (giữa hai layer kề, `after_layer: LayerId`), `locked`, `hidden`, `name`; không có `kind` | [layer.rs:118](../../crates/engine/src/layer.rs#L118) |
| `AudioTrack` | `clips`, `transitions` (crossfade), `locked`, `muted`, `name` | [layer.rs:152](../../crates/engine/src/layer.rs#L152) |
| `Layer` | `id`, `kind`, `name`, `start`, `duration`, `frame`, `motion`, `effects`, `clips`, `transitions`, `tracks`, `collapsed`, `subtitle`, `slot` | [layer.rs:173](../../crates/engine/src/layer.rs#L173) |
| `LayerKind` | `video`, `sticker`, `text`, `subtitle`, `group` | [layer.rs:59](../../crates/engine/src/layer.rs#L59) |

- `id` là số bền, khác 0, duy nhất trong cả project (kể cả trong nhóm) ([layer.rs:48](../../crates/engine/src/layer.rs#L48)) (user chốt 2026-12-12).
- Mọi thời gian bên trong layer (clip, keyframe layer, path, con của nhóm) tính từ đầu layer (user chốt 2026-12-12). Clip phải nằm trọn trong layer, không chồng nhau ([layer.rs:820](../../crates/engine/src/layer.rs#L820), [layer.rs:834](../../crates/engine/src/layer.rs#L834)).
- Layer trên một track không chồng nhau; transition của track phải trỏ một layer có layer kề sau ([layer.rs:683](../../crates/engine/src/layer.rs#L683)).
- Nhóm chỉ chứa `tracks`, không có clip; layer thường không có `tracks`; `collapsed` chỉ ở nhóm; `subtitle` có đúng khi kind là `subtitle` ([layer.rs:796](../../crates/engine/src/layer.rs#L796), [layer.rs:802](../../crates/engine/src/layer.rs#L802)) (user chốt 2026-12-12).
- Nhóm lồng tối đa 8 cấp (`MAX_GROUP_DEPTH`, [layer.rs:28](../../crates/engine/src/layer.rs#L28)); vượt thì lỗi có đường dẫn id từ nhóm ngoài cùng ([layer.rs:808](../../crates/engine/src/layer.rs#L808)) (user chốt 2026-12-12).
- Ô chờ hình của template nằm trên layer; clip trong layer không được có `slot`. Ô chờ audio giữ `slot` trên clip của `audio_tracks` (user chốt 2026-12-13).
- Track âm thanh không nhận clip chữ, censor, adjustment, ảnh, sticker; clip không chồng nhau ([layer.rs:623](../../crates/engine/src/layer.rs#L623)) (user chốt 2026-12-12).

## Khung, chuyển động, nội dung

- `LayerFrame` ([layer.rs:272](../../crates/engine/src/layer.rs#L272)): `width` (phần chiều rộng khung cha, mặc định 1), `aspect` tuỳ chọn (trống = theo khung cha, user chốt 2026-12-13), `auto_size` chỉ cho layer chữ, `padding` 0..1, `clip_content` luôn true.
- `LayerMotion` ([layer.rs:349](../../crates/engine/src/layer.rs#L349)): `x`, `y` (tâm, hệ UV 0..1 của khung cha), `scale`, `rotation`, `skew_x`/`skew_y` (trong ±89 độ), `anchor`, `opacity` tĩnh (user chốt 2026-12-13), `keyframes` theo `LayerProperty` = x/y/scale/rotation/skew_x/skew_y/opacity ([layer.rs:308](../../crates/engine/src/layer.rs#L308)), `path`, `follow` (`ref_layer` + `ref_clip`, [layer.rs:401](../../crates/engine/src/layer.rs#L401), user chốt 2026-12-13), `lock`; không được vừa follow vừa lock.
- Path thêm phương trình `anchor_x`, `anchor_y`, `scale_x`, `scale_y`, `skew_x`, `skew_y` (biến `t`, `d`, `p`); biểu thức sai thì lỗi ghi layer id và tên trường dạng `motion.path.<trường>` ([layer.rs:778](../../crates/engine/src/layer.rs#L778), [motion_path.rs:230](../../crates/engine/src/motion_path.rs#L230)) (user chốt 2026-12-12).
- `ClipContent` của clip trong layer ([layer.rs:509](../../crates/engine/src/layer.rs#L509)): `fit` (`cover` mặc định, `contain`, `stretch`, [layer.rs:422](../../crates/engine/src/layer.rs#L422)), `pan`, `zoom`, `rotation`, `crop` trên nguồn `left/top/right/bottom` ([layer.rs:472](../../crates/engine/src/layer.rs#L472)), `opacity`, `keyframes` theo `ContentProperty` = pan_x/pan_y/zoom/rotation/opacity (user chốt 2026-12-12).
- Clip trong layer không được mang trường của mô hình phẳng (`placement`, `crop`, `motion`, `follow`, `lock`) ([layer.rs:655](../../crates/engine/src/layer.rs#L655)).
- Compound clip đã bỏ hẳn (kiểu, lệnh gộp/tách, tool MCP `compound_make`/`compound_break`, menu) (user chốt 2026-12-12).

## Thao tác sửa (giai đoạn 3)

Mọi thao tác ở `crates/engine/src/layer_edit.rs`: nhận `LayerProject`, trả project mới hoặc `EditError` có layer id; project vào không đổi nên một thao tác là một bước undo (`LayerHistory`, [layer_edit.rs:1529](../../crates/engine/src/layer_edit.rs#L1529)). Kết quả luôn qua `validate_layers` ([layer_edit.rs:270](../../crates/engine/src/layer_edit.rs#L270)). (user chốt 2026-12-12)

- Layer đánh địa chỉ bằng `id` bền: `ClipKey { layer, clip }`, âm thanh `AudioClipKey { track, clip }`. Layer mới lấy id lớn nhất + 1 ([layer_edit.rs:266](../../crates/engine/src/layer_edit.rs#L266)); id giữ nguyên qua sửa, lưu và mở lại `LayerProject` (user chốt 2026-12-12).
- Track bị khoá (kể cả track của nhóm cha) từ chối mọi thao tác lên layer trong nó ([layer_edit.rs:225](../../crates/engine/src/layer_edit.rs#L225)).
- Layer nhận clip theo kind: video nhận như track video cũ, sticker nhận ảnh/sticker/censor/adjustment, text và subtitle chỉ nhận chữ, nhóm không nhận clip ([layer_edit.rs:374](../../crates/engine/src/layer_edit.rs#L374)) (user chốt 2026-12-12).
- Thả media: layer mới bọc một clip, dài bằng clip; video/ảnh khung bằng khung cha với `fit: contain`, sticker khung theo tỉ lệ nguồn, chữ bật `auto_size` ([layer_edit.rs:508](../../crates/engine/src/layer_edit.rs#L508)) (user chốt 2026-12-13).
- Dời layer theo thời gian (`move_layer_time`) hoặc sang track/nhóm khác (`move_layer`) mang theo mọi thứ bên trong vì thời gian tính từ đầu layer; nhóm không vào được chính nó hay nhóm con của nó ([layer_edit.rs:542](../../crates/engine/src/layer_edit.rs#L542), [layer_edit.rs:571](../../crates/engine/src/layer_edit.rs#L571)) (user chốt 2026-12-12).
- Keyframe layer tính từ đầu layer, phải nằm trong layer; keyframe nội dung tính từ đầu clip, phải nằm trong clip ([layer_edit.rs:623](../../crates/engine/src/layer_edit.rs#L623), [layer_edit.rs:743](../../crates/engine/src/layer_edit.rs#L743)) (user chốt 2026-12-12).
- Follow và lock loại trừ nhau: đặt cái này thì bỏ cái kia ([layer_edit.rs:658](../../crates/engine/src/layer_edit.rs#L658), [layer_edit.rs:672](../../crates/engine/src/layer_edit.rs#L672)).
- Trim layer giữ keyframe, path và clip ở nguyên thời điểm trên project (cắt mép trái thì trừ bù thời gian bên trong, path dời `origin` và giữ `span`); clip rơi ra ngoài bị xoá, clip vắt qua mép bị cắt theo; nhóm thì cắt các layer con như vậy ([layer_edit.rs:838](../../crates/engine/src/layer_edit.rs#L838)) (user chốt 2026-12-12).
- Layer một clip lấp đầy layer: kéo mép là kéo clip, dài ra theo phần nguồn còn dư ([layer_edit.rs:418](../../crates/engine/src/layer_edit.rs#L418)) (user chốt 2026-12-13).
- Tách layer: hai layer chép khung/chuyển động/effect, mỗi bên giữ phần clip và layer con của mình, bên phải dời mốc thời gian và nhận id mới cùng transition sau layer; clip vắt qua được tách bằng `split_clip` (có thể lệch chút để giữ tiếng khớp, layer tách theo chỗ clip tách) ([layer_edit.rs:984](../../crates/engine/src/layer_edit.rs#L984)) (user chốt 2026-12-12). Cắt theo cảnh/nhịp tách thành nhiều layer ([layer_edit.rs:1111](../../crates/engine/src/layer_edit.rs#L1111)) (user chốt 2026-12-13).
- Clip dài ra (đổi speed, thêm clip quá đuôi) làm layer nới theo và ripple các layer phía sau trên cùng track; layer không tự co ([layer_edit.rs:424](../../crates/engine/src/layer_edit.rs#L424)) (user chốt 2026-12-13).
- Gom nhóm: các layer phải cùng cha; nhóm bằng khung cha, không chuyển động, nên hình giữ nguyên; mỗi track có layer được gom thành một track con theo đúng thứ tự ([layer_edit.rs:1158](../../crates/engine/src/layer_edit.rs#L1158)) (user chốt 2026-12-12).
- Bỏ nhóm: opacity nhóm nhân vào con; khung khác khung cha, chuyển động khác opacity tĩnh, effect hay `slot` của nhóm thì từ chối kèm tên trường ([layer_edit.rs:1210](../../crates/engine/src/layer_edit.rs#L1210)) (user chốt 2026-12-13).
- Kiểm duyệt khuôn mặt tự bọc nhóm {video, các layer censor}, mỗi censor một track con phía trên video ([layer_edit.rs:1265](../../crates/engine/src/layer_edit.rs#L1265)) (user chốt 2026-12-13).
- Ken Burns và auto reframe ghi keyframe nội dung (zoom/pan, `fit: cover`), không đụng chuyển động layer ([layer_edit.rs:1293](../../crates/engine/src/layer_edit.rs#L1293), [layer_edit.rs:1334](../../crates/engine/src/layer_edit.rs#L1334)); bake follow ghi keyframe layer X/Y (Scale, Rotation nếu follow theo), follow phối cảnh bị từ chối ([layer_edit.rs:1405](../../crates/engine/src/layer_edit.rs#L1405)) (user chốt 2026-12-12).
- Dán thuộc tính: nhóm "Chuyển động layer" (motion, frame, effect) giữa các layer, nội dung clip giữa các clip; phần không dán được thì trả danh sách bỏ qua kèm lý do ([layer_edit.rs:1477](../../crates/engine/src/layer_edit.rs#L1477), [layer_edit.rs:1513](../../crates/engine/src/layer_edit.rs#L1513)) (user chốt 2026-12-13).
- Thao tác chạm transition giữa hai layer (dời, gom nhóm, bỏ nhóm, trim mép có transition) bị từ chối với id layer, không tự xoá transition. (tạm, chờ user duyệt)

## Render (giai đoạn 2)

Lịch và render hình chạy thẳng trên `LayerProject` (`crates/engine/src/layer_render.rs` cho hình học và cảnh, vòng vẽ `Draw` trong `crates/engine/src/render.rs`). Âm thanh vẫn trộn trên khung nhìn phẳng (mục "Ánh xạ tạm").

- Mỗi layer vẽ lên một canvas đứng thay cho khung của nó (ảnh cỡ khung xuất, hệ 0..1 của ảnh là hệ 0..1 của khung), nên mọi thứ ra ngoài khung bị cắt; canvas rồi được đặt lên canvas cha (nhóm hoặc khung xuất) theo 4 góc khung ([render.rs:539](../../crates/engine/src/render.rs#L539)) (user chốt 2026-12-12).
- Đường nhanh: layer bằng đúng khung cha, không chuyển động, opacity 1, không effect layer thì không tạo canvas riêng, clip vẽ thẳng lên canvas cha; clip có hộp phủ đúng cả khung và đục thì compositor trả lại chính ảnh nguồn, không tốn lượt vẽ ([layer_render.rs:172](../../crates/engine/src/layer_render.rs#L172), [compositor.rs:1951](../../crates/d3d12-backend/src/compositor.rs#L1951)) (user chốt 2026-12-12).
- Khung: rộng `width` phần chiều rộng cha; `aspect` trống thì cao `width` phần chiều cao cha (giữ hình dạng cha) ([layer_render.rs:150](../../crates/engine/src/layer_render.rs#L150)) (user chốt 2026-12-13).
- Chuyển động layer: tâm `x`, `y` cộng độ dời path; scale nhân `scale_x`/`scale_y` của path; skew cộng skew path; xoay cộng xoay path; tất cả quanh tâm xoay `anchor` (path `anchor_x`/`anchor_y` thay anchor tĩnh, đổi điểm quay mà không kéo dời khung); xoay tính bằng pixel nên khung không vuông không bị méo ([layer_render.rs:200](../../crates/engine/src/layer_render.rs#L200)) (user chốt 2026-12-12). Thứ tự áp: scale, rồi skew, rồi xoay. (tạm, chờ user duyệt)
- Giá trị không hữu hạn (keyframe hay phương trình path, kể cả `dir`) là lỗi render ghi layer id, trường và thời điểm, không bao giờ coi như 0 ([layer_render.rs:200](../../crates/engine/src/layer_render.rs#L200), [motion_path.rs:345](../../crates/engine/src/motion_path.rs#L345)) (user chốt 2026-12-12).
- Nội dung clip: cắt `crop` trên nguồn, rồi `fit` theo tỉ lệ phần đã cắt (`cover` phủ kín khung, `contain` vừa khung, `stretch` ép đúng khung), nhân `zoom`, đặt tâm ở `pan`, xoay `rotation`; keyframe nội dung tính từ đầu clip ([layer_render.rs:87](../../crates/engine/src/layer_render.rs#L87), [layer_render.rs:241](../../crates/engine/src/layer_render.rs#L241)) (user chốt 2026-12-12). Có crop thì compositor vẽ 2 lượt: lượt đầu đưa phần crop lên cả ảnh, lượt sau đặt ảnh đó ([layer_render.rs:106](../../crates/engine/src/layer_render.rs#L106)).
- Animation vào/ra của clip (dời, zoom, giãn, xoay) đo theo khung layer và bị khung cắt ([layer_render.rs:87](../../crates/engine/src/layer_render.rs#L87)) (user chốt 2026-12-13).
- Nhóm: track con vẽ lên canvas của khung nhóm theo đúng thứ tự, thời gian tính từ đầu nhóm, lồng bao nhiêu cấp cũng vậy (validate giới hạn 8) ([render.rs:439](../../crates/engine/src/render.rs#L439)) (user chốt 2026-12-12).
- Censor và adjustment chỉ tác động phần đã vẽ bên dưới chúng **trong cùng nhóm**; ở cấp ngoài cùng hoặc khi bên dưới chưa có gì thì không làm gì ([render.rs:507](../../crates/engine/src/render.rs#L507)) (user chốt 2026-12-12). Vùng censor là khung layer censor (cả xoay, xiên, follow) (user chốt 2026-12-13). Adjustment tác động cả canvas nhóm, không giới hạn trong khung của nó. (tạm, chờ user duyệt)
- Transition giữa hai clip chạy trong canvas khung layer; transition giữa hai layer kề trên một track chạy trên canvas cha, cửa sổ đặt giữa chỗ nối như transition clip, mỗi bên quá mép thì giữ clip gần nhất ([render.rs:470](../../crates/engine/src/render.rs#L470), [layer_render.rs:271](../../crates/engine/src/layer_render.rs#L271), [layer_render.rs:329](../../crates/engine/src/layer_render.rs#L329)) (user chốt 2026-12-12).
- Opacity layer (tĩnh, keyframe) và effect layer (keyframe tính từ đầu layer) áp lên canvas đã ghép của layer, sau opacity/effect của clip ([render.rs:539](../../crates/engine/src/render.rs#L539)) (user chốt 2026-12-12, 2026-12-13).
- Follow/lock: cả khung bám vật thể, kể cả phối cảnh (bẻ 4 góc khung theo homography), tính trên khung xuất rồi đưa về hệ của cha; lock đọc vật thể qua clip đang hiện; nhóm không lock được ([layer_render.rs:347](../../crates/engine/src/layer_render.rs#L347)) (user chốt 2026-12-12, 2026-12-13).
- Layer chữ `auto_size` và layer phụ đề tạm lấy khung bằng khung cha, chữ `fit` trong đó; chưa đo hộp chữ lớn nhất (quyết định 23, 24) và chưa vẽ chữ sắc theo scale layer. (tạm, chờ user duyệt)
- Lỗi vẽ của một layer ghi `frame N, layer <id>, clip <i>: <lý do>`, không thay bằng ảnh trống ([render.rs:594](../../crates/engine/src/render.rs#L594)) (user chốt 2026-12-12).

## Ánh xạ tạm sang mô hình phẳng (giai đoạn 1-2)

Tạm thời, bỏ ở giai đoạn 4-6 khi editor chuyển sang `LayerProject` (user chốt 2026-12-13, quyết định 19: giữa các giai đoạn app được phép chạy sai, chỉ cần build và test xanh).

- Chỗ chuyển DUY NHẤT là `Project::layer_project` ([project.rs:1789](../../crates/engine/src/project.rs#L1789)): project phẳng đọc từ file giữ `LayerProject` gốc (`layer_origin`), chưa sửa thì trả nguyên layer gốc (đủ nhóm, skew, effect layer…); đã sửa hoặc không từ file thì đổi bằng `LayerProject::from_flat`. Render và lưu file đều đi qua đây. (tạm, chờ user duyệt)
- Đọc: `LayerProject::to_flat`/`flat_view` ([layer.rs:1020](../../crates/engine/src/layer.rs#L1020)) cho khung nhìn phẳng (timeline, inspector, thao tác phẳng, trộn âm thanh), không từ chối gì nữa: clip của layer trải lên track phẳng, cộng `start` của layer và các nhóm bọc ngoài; track con của nhóm nằm ngay sau track của nhóm, `hidden`/`locked` thừa hưởng từ track bọc ngoài nên track hay nhóm cha ẩn thì tắt tiếng video bên trong ([layer.rs:1049](../../crates/engine/src/layer.rs#L1049)) (user chốt 2026-12-13, quyết định 14). Thứ khung nhìn phẳng không có (nhóm, effect/opacity layer, skew, anchor, phương trình path mới, `auto_size`/`aspect`, zoom/pan/xoay nội dung) chỉ vắng khỏi khung nhìn, vẫn được vẽ. (tạm, chờ user duyệt)
- Sửa khung nhìn phẳng của một file có những thứ trên rồi lưu thì mất chúng (lưu qua `from_flat`); ghi backlog, hết khi editor sửa thẳng `LayerProject`. (tạm, chờ user duyệt)
- Ghi: `LayerProject::from_flat` ([layer.rs:920](../../crates/engine/src/layer.rs#L920)) bọc mỗi clip một layer (track phụ đề thành một layer `subtitle` chứa mọi câu), censor/adjustment thành layer `sticker`; `placement` thành `frame.width` và tâm, với tâm y tính như nguồn cùng tỉ lệ khung xuất; xoay, keyframe x/y/width/xoay, path, follow, lock lên layer; opacity, crop lên nội dung với `fit: contain` ([layer.rs:1105](../../crates/engine/src/layer.rs#L1105)). Id layer đánh lại từ 1 mỗi lần đổi. Vì censor/adjustment của mô hình phẳng tác động mọi track bên dưới, các track từ dưới cùng tới track cao nhất có censor/adjustment được bọc vào một nhóm bằng khung xuất, để hình giữ như cũ ([layer.rs:974](../../crates/engine/src/layer.rs#L974)). (tạm, chờ user duyệt)
- `Project::from_flat_json` chỉ cho test viết theo hình phẳng cũ, không bao giờ cho file người dùng.

## Câu hỏi còn mở

- Tâm y khi chuyển `placement` sang layer giả định nguồn cùng tỉ lệ khung xuất (không có resolver khi đọc/ghi), và khung của clip đã đặt chỗ lấy hình dạng khung xuất; hết ý nghĩa khi giai đoạn 4-6 bỏ mô hình phẳng. (tạm, chờ user duyệt)
- Sketch JSON trong spec ghi `frame_rate: "30/1"` và censor không có `aspect`; code đọc `{num, den}` và `CensorContent.aspect` còn bắt buộc tới giai đoạn 2 (quyết định 5 bỏ `aspect`).
