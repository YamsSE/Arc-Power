#pragma once

#include <algorithm>
#include <cmath>
#include <cstdio>
#include <cstring>
#include <vector>

// ASR cursor coordinates are maintained in physical pixels on this helper's
// per-monitor-v2 thread. The OS pointer remains in the game's source client;
// a separate, click-through sprite marks its position in the enlarged view.
class CursorTransform {
 public:
  // Route-specific stop restore. SCALE keeps the enlarged-position restore and
  // game WM_SETCURSOR post; ASR leaves the pointer inside the game client and
  // never posts WM_SETCURSOR. Stored at arm.
  enum class RestoreMode { Scale, Asr };
 private:
  static constexpr wchar_t kSpriteClass[] = L"ArcPowerScaledCursorV1";
  static constexpr UINT kRedraw = WM_APP + 72;
  inline static CursorTransform* current_{};
  HWND overlay_{}, target_{}, sprite_{};
  DWORD pid_{};
  // viewport_ is the image the overlay draws (it may overflow the output when
  // the fill crops); clip_ is the part of it the output can show and therefore
  // the band the sprite and the transformed pointer stay inside.
  RECT source_{}, viewport_{}, clip_{};
  POINT visual_{}, mapped_{}, preArm_{};
  // observed_ is the last event position this hook actually processed, or the
  // position the last warp actually reached. It is not the warp's intended
  // target: an external clamp must be absorbed, not reported as motion.
  POINT observed_{};
  double preciseX_{}, preciseY_{};
  HHOOK hook_{};
  HCURSOR shape_{};
  HCURSOR capturedShape_{};
  HCURSOR shapeSource_{}, capturedSource_{};
  bool cursorCaptured_{};
  bool maskOnly_{};
  int width_{32}, height_{32}, hotspotX_{}, hotspotY_{};
  int sourceWidth_{}, sourceHeight_{};
  bool active_{}, redrawPending_{}, warping_{};
  RestoreMode restoreMode_{RestoreMode::Scale};

  static bool valid(const RECT& r) { return r.right > r.left && r.bottom > r.top; }
  static bool contains(const RECT& r, POINT p) { return p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom; }
  static bool shouldHandle(bool active, bool warping, bool injected, bool foreground) {
    return active && !warping && !injected && foreground;
  }
  // One pixel-centre convention for every image/source/pointer/inverse map:
  // the centre of integer pixel p maps to (p + 0.5) * to / from, floored and
  // clamped to a valid destination pixel.
  static LONG transformAxis(LONG value, LONG origin, LONG extent, LONG destinationOrigin, LONG destinationExtent) {
    if (extent <= 0 || destinationExtent <= 0) return destinationOrigin;
    const auto clamped = (std::clamp)(value - origin, 0L, extent - 1);
    long long mapped = (2LL * clamped + 1) * destinationExtent / (2LL * extent);
    mapped = (std::clamp)(mapped, 0LL, static_cast<long long>(destinationExtent) - 1);
    return destinationOrigin + static_cast<LONG>(mapped);
  }
  static POINT mapPoint(POINT p, const RECT& from, const RECT& to) {
    return {transformAxis(p.x, from.left, from.right - from.left, to.left, to.right - to.left),
            transformAxis(p.y, from.top, from.bottom - from.top, to.top, to.bottom - to.top)};
  }
  static int scaledHotspot(int hotspot, double scale) {
    return static_cast<int>(std::lround(static_cast<double>(hotspot) * scale));
  }
  static POINT clampToBand(POINT point, const RECT& band) {
    return {(std::clamp)(point.x, band.left, band.right - 1),
            (std::clamp)(point.y, band.top, band.bottom - 1)};
  }
  struct CursorMotion {
    double preciseX{}, preciseY{};
    POINT visual{}, observed{};
  };
  // Integrate only the motion the pointer actually made: the delta is measured
  // from observed_, never from the previous warp target. After a warp the caller
  // absorbs the position it actually reached (absorbWarp), so a clamp mismatch
  // never returns as a jump on the next event.
  static CursorMotion advanceMotion(CursorMotion motion, POINT event,
      const RECT& source, const RECT& viewport, const RECT& clip) {
    const auto sw = source.right - source.left;
    const auto sh = source.bottom - source.top;
    const auto vw = viewport.right - viewport.left;
    const auto vh = viewport.bottom - viewport.top;
    const RECT& band = IsRectEmpty(&clip) ? viewport : clip;
    motion.preciseX = (std::clamp)(motion.preciseX
            + static_cast<double>(event.x - motion.observed.x) * vw / sw,
        static_cast<double>(band.left), static_cast<double>(band.right - 1));
    motion.preciseY = (std::clamp)(motion.preciseY
            + static_cast<double>(event.y - motion.observed.y) * vh / sh,
        static_cast<double>(band.top), static_cast<double>(band.bottom - 1));
    // lround keeps negative (left/top monitor) coordinates rounding away from
    // zero instead of truncating toward zero.
    motion.visual = {static_cast<LONG>(std::lround(motion.preciseX)),
                     static_cast<LONG>(std::lround(motion.preciseY))};
    motion.observed = event;
    return motion;
  }
  // The warp is closed-loop: whatever position it produced becomes the new
  // baseline, so SetCursorPos mismatches are absorbed instead of replayed.
  static CursorMotion absorbWarp(CursorMotion motion, POINT achieved) {
    motion.observed = achieved;
    return motion;
  }
  // Black/white renders recover premultiplied color and alpha for color icons.
  // Reject XOR pixels, which cannot be represented by a background-independent
  // alpha sprite.
  static bool alphaPixel(DWORD black, DWORD white, DWORD& output) {
    int alpha = -1;
    for (int shift = 0; shift <= 16; shift += 8) {
      const int b = (black >> shift) & 255, w = (white >> shift) & 255;
      const int a = 255 - (w - b);
      if (a < 0 || a > 255 || b > a) return false;
      if (alpha < 0) alpha = a;
      else if (std::abs(alpha - a) > 2) return false;
      else alpha = (std::max)(alpha, a);
    }
    output = (static_cast<DWORD>(alpha) << 24) | (black & 0x00ffffff);
    return true;
  }
  // Monochrome (ICONINFO hbmColor == NULL) AND/XOR mask pixels as premultiplied
  // BGRA. Inversion (AND=1, XOR=1) cannot be represented in alpha; it uses a
  // documented opaque mid-grey approximation so the cursor stays visible.
  static bool maskPixel(bool andBit, bool xorBit, DWORD& output) {
    if (andBit && !xorBit) { output = 0x00000000u; return true; }      // transparent
    if (!andBit && !xorBit) { output = 0xFF000000u; return true; }     // opaque black
    if (!andBit && xorBit) { output = 0xFFFFFFFFu; return true; }      // opaque white
    output = 0xFF808080u;                                              // inversion approximation
    return true;
  }
  // Convert the mask-only ICONINFO (top AND, bottom XOR) to a valid
  // premultiplied sprite at the scaled output size, sampling pixel centres.
  static bool maskOnlyPixels(ICONINFO& icon, int outWidth, int outHeight, DWORD* pixels) {
    if (!pixels || !icon.hbmMask || icon.hbmColor || outWidth < 1 || outHeight < 1) return false;
    BITMAP bitmap{};
    if (!GetObjectW(icon.hbmMask, sizeof(bitmap), &bitmap) || bitmap.bmWidth < 1 ||
        bitmap.bmHeight < 2 || (bitmap.bmHeight & 1)) return false;
    const int maskWidth = bitmap.bmWidth, maskHeight = bitmap.bmHeight / 2;
    if (maskWidth < 1 || maskHeight < 1 || maskWidth > 512 || maskHeight > 512) return false;
    const int stride = ((maskWidth + 31) / 32) * 4;
    std::vector<unsigned char> bits(static_cast<size_t>(stride) * static_cast<size_t>(bitmap.bmHeight));
    HDC dc = CreateCompatibleDC(nullptr);
    if (!dc) return false;
    BITMAPINFO info{};
    info.bmiHeader.biSize = sizeof(BITMAPINFOHEADER);
    info.bmiHeader.biWidth = maskWidth;
    info.bmiHeader.biHeight = -bitmap.bmHeight; // top-down: first half AND, second half XOR
    info.bmiHeader.biPlanes = 1;
    info.bmiHeader.biBitCount = 1;
    info.bmiHeader.biCompression = BI_RGB;
    const int rows = GetDIBits(dc, icon.hbmMask, 0, static_cast<UINT>(bitmap.bmHeight),
        bits.data(), &info, DIB_RGB_COLORS);
    DeleteDC(dc);
    if (rows != bitmap.bmHeight) return false;
    for (int y = 0; y < outHeight; ++y) {
      const int sy = (std::clamp)(static_cast<int>((2LL * y + 1) * maskHeight / (2LL * outHeight)), 0, maskHeight - 1);
      for (int x = 0; x < outWidth; ++x) {
        const int sx = (std::clamp)(static_cast<int>((2LL * x + 1) * maskWidth / (2LL * outWidth)), 0, maskWidth - 1);
        const unsigned char* andRow = bits.data() + static_cast<size_t>(sy) * stride;
        const unsigned char* xorRow = bits.data() + static_cast<size_t>(maskHeight + sy) * stride;
        const bool andBit = ((andRow[sx / 8] >> (7 - (sx & 7))) & 1) != 0;
        const bool xorBit = ((xorRow[sx / 8] >> (7 - (sx & 7))) & 1) != 0;
        if (!maskPixel(andBit, xorBit, pixels[y * outWidth + x])) return false;
      }
    }
    return true;
  }
  static LRESULT CALLBACK spriteProc(HWND hwnd, UINT message, WPARAM wparam, LPARAM lparam) {
    if (message == WM_NCHITTEST) return HTTRANSPARENT;
    return DefWindowProcW(hwnd, message, wparam, lparam);
  }
  bool updateSpriteImage() {
    if (!sprite_ || !shape_ || width_ < 1 || height_ < 1 || sourceWidth_ < 1 || sourceHeight_ < 1) return false;
    BITMAPINFO info{}; info.bmiHeader.biSize = sizeof(BITMAPINFOHEADER);
    info.bmiHeader.biWidth = width_; info.bmiHeader.biHeight = -height_;
    info.bmiHeader.biPlanes = 1; info.bmiHeader.biBitCount = 32; info.bmiHeader.biCompression = BI_RGB;
    HDC screen = GetDC(nullptr); if (!screen) return false;
    HDC blackDC = CreateCompatibleDC(screen);
    void* blackBits = nullptr;
    HBITMAP blackBitmap = CreateDIBSection(screen, &info, DIB_RGB_COLORS, &blackBits, nullptr, 0);
    bool ok = false;
    if (blackDC && blackBitmap && blackBits) {
      HGDIOBJ oldBlack = SelectObject(blackDC, blackBitmap);
      if (oldBlack && oldBlack != HGDI_ERROR) {
        if (maskOnly_) {
          ICONINFO icon{};
          if (GetIconInfo(shape_, &icon)) {
            ok = maskOnlyPixels(icon, width_, height_, static_cast<DWORD*>(blackBits));
            if (icon.hbmColor) DeleteObject(icon.hbmColor);
            if (icon.hbmMask) DeleteObject(icon.hbmMask);
          }
        } else {
          HDC whiteDC = CreateCompatibleDC(screen);
          void* whiteBits = nullptr;
          HBITMAP whiteBitmap = CreateDIBSection(screen, &info, DIB_RGB_COLORS, &whiteBits, nullptr, 0);
          if (whiteDC && whiteBitmap && whiteBits) {
            HGDIOBJ oldWhite = SelectObject(whiteDC, whiteBitmap);
            if (oldWhite && oldWhite != HGDI_ERROR) {
              RECT rect{0, 0, width_, height_};
              FillRect(blackDC, &rect, static_cast<HBRUSH>(GetStockObject(BLACK_BRUSH)));
              FillRect(whiteDC, &rect, static_cast<HBRUSH>(GetStockObject(WHITE_BRUSH)));
              if (DrawIconEx(blackDC, 0, 0, shape_, width_, height_, 0, nullptr, DI_NORMAL) &&
                  DrawIconEx(whiteDC, 0, 0, shape_, width_, height_, 0, nullptr, DI_NORMAL)) {
                GdiFlush();
                auto* blacks = static_cast<DWORD*>(blackBits); auto* whites = static_cast<DWORD*>(whiteBits);
                ok = true;
                for (int i = 0; i < width_ * height_; ++i) {
                  DWORD pixel{}; if (!alphaPixel(blacks[i], whites[i], pixel)) { ok = false; break; }
                  blacks[i] = pixel;
                }
              }
            }
            if (oldWhite && oldWhite != HGDI_ERROR) SelectObject(whiteDC, oldWhite);
          }
          if (whiteBitmap) DeleteObject(whiteBitmap);
          if (whiteDC) DeleteDC(whiteDC);
        }
        if (ok) {
          GdiFlush();
          POINT destination{visual_.x - hotspotX_, visual_.y - hotspotY_}, origin{0, 0};
          SIZE size{width_, height_}; BLENDFUNCTION blend{AC_SRC_OVER, 0, 255, AC_SRC_ALPHA};
          ok = UpdateLayeredWindow(sprite_, screen, &destination, &size, blackDC, &origin, 0, &blend, ULW_ALPHA) != FALSE;
        }
      }
      if (oldBlack && oldBlack != HGDI_ERROR) SelectObject(blackDC, oldBlack);
    }
    if (blackBitmap) DeleteObject(blackBitmap);
    if (blackDC) DeleteDC(blackDC); ReleaseDC(nullptr, screen);
    return ok;
  }
  bool createSprite() {
    WNDCLASSW wc{}; wc.lpfnWndProc = spriteProc; wc.hInstance = GetModuleHandleW(nullptr); wc.lpszClassName = kSpriteClass;
    if (!RegisterClassW(&wc) && GetLastError() != ERROR_CLASS_ALREADY_EXISTS) return false;
    sprite_ = CreateWindowExW(WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
        kSpriteClass, L"", WS_POPUP, 0, 0, width_, height_, nullptr, nullptr, wc.hInstance, this);
    if (!sprite_) return false;
    SetWindowDisplayAffinity(sprite_, WDA_EXCLUDEFROMCAPTURE);
    return true;
  }
  // The sprite is a drawing of the game's shape, never part of routing. Dropping
  // it keeps the hook, the warp and the mapped pointer exactly as they are.
  void dropSprite() {
    if (sprite_) { DestroyWindow(sprite_); sprite_ = nullptr; }
    if (shape_) { DestroyCursor(shape_); shape_ = nullptr; }
    shapeSource_ = nullptr;
    maskOnly_ = false;
    sourceWidth_ = sourceHeight_ = 0;
  }
  static LRESULT CALLBACK mouseProc(int code, WPARAM message, LPARAM data) {
    auto* state = current_;
    if (code == HC_ACTION && state &&
        (message == WM_MOUSEMOVE || message == WM_LBUTTONDOWN || message == WM_LBUTTONUP ||
         message == WM_RBUTTONDOWN || message == WM_RBUTTONUP || message == WM_MBUTTONDOWN ||
         message == WM_MBUTTONUP || message == WM_XBUTTONDOWN || message == WM_XBUTTONUP ||
         message == WM_MOUSEWHEEL || message == WM_MOUSEHWHEEL)) {
      const auto* event = reinterpret_cast<const MSLLHOOKSTRUCT*>(data);
      if (event && shouldHandle(state->active_, state->warping_, (event->flags & LLMHF_INJECTED) != 0, GetForegroundWindow() == state->target_)) {
        DWORD actualPid{};
        if (!state->active_ || !IsWindow(state->target_) || GetAncestor(state->target_, GA_ROOT) != state->target_ ||
            !GetWindowThreadProcessId(state->target_, &actualPid) || actualPid != state->pid_ ||
            GetForegroundWindow() != state->target_)
          return CallNextHookEx(state->hook_, code, message, data);
        // Integrate from the last event actually seen, then close the warp loop:
        // read back where SetCursorPos really landed and make that the baseline.
        CursorMotion motion{state->preciseX_, state->preciseY_, state->visual_, state->observed_};
        motion = advanceMotion(motion, event->pt, state->source_, state->viewport_, state->clip_);
        state->preciseX_ = motion.preciseX;
        state->preciseY_ = motion.preciseY;
        state->visual_ = motion.visual;
        state->observed_ = motion.observed;
        state->mapped_ = mapPoint(state->visual_, state->viewport_, state->source_);
        if (event->pt.x != state->mapped_.x || event->pt.y != state->mapped_.y) {
          if (state->active_ && GetForegroundWindow() == state->target_) {
            state->warping_ = true; SetCursorPos(state->mapped_.x, state->mapped_.y); state->warping_ = false;
            POINT achieved{};
            state->observed_ = GetCursorPos(&achieved) ? achieved : state->mapped_;
          }
        }
        if (state->overlay_ && !state->redrawPending_) {
          state->redrawPending_ = PostMessageW(state->overlay_, kRedraw, 0, 0) != FALSE;
        }
      }
    }
    return CallNextHookEx(state ? state->hook_ : nullptr, code, message, data);
  }
  void moveSprite() {
    if (!sprite_) return;
    SetWindowPos(sprite_, HWND_TOPMOST, visual_.x - hotspotX_, visual_.y - hotspotY_, width_, height_, SWP_NOACTIVATE | SWP_SHOWWINDOW);
  }
  struct StopRestorePlan { bool move; POINT point; bool postCursor; };
  static StopRestorePlan planStop(bool wasActive, bool targetValid, bool foreground, RestoreMode mode,
      const RECT& source, POINT current, bool currentKnown, POINT visual, POINT observed, POINT mapped, POINT preArm) {
    StopRestorePlan plan{false, {}, false};
    if (!targetValid) return plan;
    if (mode == RestoreMode::Asr) {
      if (!wasActive || !foreground) return plan;
      // Leave the pointer in the game client when it is already there; otherwise
      // use the last achieved/observed client point, then the mapped point, then
      // the pre-arm point. Never visual_ (the enlarged output position).
      if (currentKnown && contains(source, current)) return plan;
      POINT point = preArm;
      if (contains(source, observed)) point = observed;
      else if (contains(source, mapped)) point = mapped;
      plan.move = true; plan.point = point; plan.postCursor = false;
      return plan;
    }
    if (wasActive && foreground) { plan.move = true; plan.point = visual; }
    plan.postCursor = foreground;
    return plan;
  }
 public:
  ~CursorTransform() { stop(); }
  bool active() const { return active_; }
  // Capture before showing the overlay, whose cursor handler changes the cursor.
  // A caller that already knows the game's shape passes it explicitly: the ASR
  // host may be holding its own invisible blank in GetCursorInfo by then.
  bool captureCursor(HCURSOR shape = nullptr) {
    if (capturedShape_) { DestroyCursor(capturedShape_); capturedShape_ = nullptr; }
    cursorCaptured_ = false; capturedSource_ = nullptr;
    if (shape) {
      capturedShape_ = reinterpret_cast<HCURSOR>(CopyIcon(shape));
      if (!capturedShape_) return false;
      capturedSource_ = shape;
      cursorCaptured_ = true;
      return true;
    }
    CURSORINFO info{sizeof(info)};
    if (!GetCursorInfo(&info)) return false;
    if (info.flags & CURSOR_SHOWING) {
      if (!info.hCursor) return false;
      capturedShape_ = reinterpret_cast<HCURSOR>(CopyIcon(info.hCursor));
      if (!capturedShape_) return false;
      capturedSource_ = info.hCursor;
    }
    cursorCaptured_ = true;
    return true;
  }
  // Arm without a shape: the transform still owns the pointer (it warps it into
  // the game's client and maps it back) but draws nothing. The game answered
  // FALSE, so the pointer it shows is the game's own and no sprite may cover it.
  bool captureCursorWithoutShape() {
    if (capturedShape_) { DestroyCursor(capturedShape_); capturedShape_ = nullptr; }
    capturedSource_ = nullptr;
    cursorCaptured_ = true;
    return true;
  }
  // Decide what is drawn over the enlargement. Routing never reads this: the
  // warp, the hook and the mapped messages continue while the game wants no
  // pointer, so "no sprite" is an ordinary armed state instead of a teardown.
  // A changed shape (a spinner that became an arrow) replaces the drawing only.
  // Shape-metric, sprite-creation, conversion and UpdateLayeredWindow failures
  // are non-fatal: the sprite is dropped but the transform stays active.
  bool drawSprite(HCURSOR source, bool wanted) {
    if (!active_) return !wanted;
    if (!wanted) { dropSprite(); return true; }
    if (!source) { dropSprite(); return false; }
    if (source == shapeSource_ && sprite_) return true;
    HCURSOR copy = reinterpret_cast<HCURSOR>(CopyIcon(source));
    if (!copy) { dropSprite(); return false; }
    if (shape_) DestroyCursor(shape_);
    shape_ = copy; shapeSource_ = source;
    maskOnly_ = false; sourceWidth_ = sourceHeight_ = 0;
    if (!applyShapeMetrics()) { dropSprite(); return false; }
    if (!sprite_ && !createSprite()) { dropSprite(); return false; }
    if (!updateSpriteImage()) { dropSprite(); return false; }
    moveSprite();
    return true;
  }
  bool matches(HWND overlay, HWND target, DWORD pid, const RECT& source, const RECT& viewport,
      const RECT& clip = {}) const {
    const RECT& band = IsRectEmpty(&clip) ? viewport : clip;
    return active_ && overlay_ == overlay && target_ == target && pid_ == pid &&
        EqualRect(&source_, &source) && EqualRect(&viewport_, &viewport) && EqualRect(&clip_, &band);
  }
  bool handleRedraw(UINT message) {
    if (message != kRedraw) return false;
    redrawPending_ = false; if (active_) moveSprite(); return true;
  }
  bool applyShapeMetrics() {
    maskOnly_ = false;
    if (!shape_) return false;
    ICONINFO icon{};
    if (!GetIconInfo(shape_, &icon)) return false;
    BITMAP bitmap{}; const HBITMAP image = icon.hbmColor ? icon.hbmColor : icon.hbmMask;
    bool bitmapValid = image && GetObjectW(image, sizeof(bitmap), &bitmap) && bitmap.bmWidth > 0 && bitmap.bmHeight > 0;
    int sourceHeight{};
    if (bitmapValid) {
      if (icon.hbmColor) sourceHeight = bitmap.bmHeight;
      else if (bitmap.bmHeight >= 2 && (bitmap.bmHeight & 1) == 0) sourceHeight = bitmap.bmHeight / 2;
      else bitmapValid = false;
    }
    if (bitmapValid && sourceHeight > 0) {
      maskOnly_ = !icon.hbmColor;
      sourceWidth_ = bitmap.bmWidth;
      sourceHeight_ = sourceHeight;
      const double sx = static_cast<double>(viewport_.right - viewport_.left) / (source_.right - source_.left);
      const double sy = static_cast<double>(viewport_.bottom - viewport_.top) / (source_.bottom - source_.top);
      width_ = (std::clamp)(static_cast<int>(bitmap.bmWidth * sx), 1, 128);
      height_ = (std::clamp)(static_cast<int>(sourceHeight * sy), 1, 128);
      hotspotX_ = scaledHotspot(icon.xHotspot, sx); hotspotY_ = scaledHotspot(icon.yHotspot, sy);
    } else bitmapValid = false;
    if (icon.hbmColor) DeleteObject(icon.hbmColor); if (icon.hbmMask) DeleteObject(icon.hbmMask);
    return bitmapValid;
  }
  bool arm(HWND overlay, HWND target, DWORD pid, const RECT& source, const RECT& viewport, const RECT& clip = {},
      RestoreMode mode = RestoreMode::Scale) {
    if (active_) return true;
    const RECT& band = IsRectEmpty(&clip) ? viewport : clip;
    DWORD actual{}; if (!cursorCaptured_ || !overlay || !target || !pid || !valid(source) || !valid(viewport) || !valid(band) ||
        GetForegroundWindow() != target || !GetWindowThreadProcessId(target, &actual) || actual != pid) return false;
    POINT original{}; if (!GetCursorPos(&original)) return false;
    overlay_ = overlay; target_ = target; pid_ = pid; source_ = source; viewport_ = viewport; clip_ = band;
    preArm_ = original;
    restoreMode_ = mode;
    const POINT initial = contains(source_, original) ? mapPoint(original, source_, viewport_)
        : contains(band, original) ? original
        : POINT{band.left + (band.right - band.left) / 2, band.top + (band.bottom - band.top) / 2};
    // Clamp the initial visual point into the visible band (cover crops the
    // viewport): otherwise the first move would snap the sprite and the warped
    // pointer from a cropped band into the visible client.
    visual_ = clampToBand(initial, band);
    mapped_ = mapPoint(visual_, viewport_, source_);
    preciseX_ = visual_.x; preciseY_ = visual_.y;
    shape_ = capturedShape_; capturedShape_ = nullptr; shapeSource_ = capturedSource_; capturedSource_ = nullptr; cursorCaptured_ = false;
    maskOnly_ = false; sourceWidth_ = sourceHeight_ = 0;
    // Sprite setup failure is non-fatal: routing still arms. The runtime's
    // first drawSprite retries with the live shape, or downgrades visibly.
    if (shape_) {
      if (!applyShapeMetrics() || !createSprite() || !updateSpriteImage()) dropSprite();
    }
    current_ = this;
    hook_ = SetWindowsHookExW(WH_MOUSE_LL, mouseProc, GetModuleHandleW(nullptr), 0);
    if (!hook_) { current_ = nullptr; stop(); return false; }
    active_ = true;
    warping_ = true; const bool positioned = SetCursorPos(mapped_.x, mapped_.y) != FALSE; warping_ = false;
    if (!positioned) { active_ = false; stop(); return false; }
    // Start from the position the initial warp actually reached, not the target
    // it asked for.
    POINT achieved{};
    observed_ = GetCursorPos(&achieved) ? achieved : mapped_;
    moveSprite(); return true;
  }
  void stop() noexcept {
    const bool wasActive = active_; active_ = false;
    if (hook_) { UnhookWindowsHookEx(hook_); hook_ = nullptr; }
    if (current_ == this) current_ = nullptr;
    if (sprite_) { DestroyWindow(sprite_); sprite_ = nullptr; }
    if (shape_) { DestroyCursor(shape_); shape_ = nullptr; }
    if (capturedShape_) { DestroyCursor(capturedShape_); capturedShape_ = nullptr; }
    cursorCaptured_ = false; shapeSource_ = nullptr; capturedSource_ = nullptr; clip_ = {};
    maskOnly_ = false; sourceWidth_ = sourceHeight_ = 0;
    DWORD actualPid = 0;
    const bool targetValid = target_ && IsWindow(target_) && GetAncestor(target_, GA_ROOT) == target_ &&
        GetWindowThreadProcessId(target_, &actualPid) && actualPid == pid_;
    const bool foreground = targetValid && GetForegroundWindow() == target_;
    POINT current{}; const bool currentKnown = GetCursorPos(&current) != FALSE;
    const StopRestorePlan plan = targetValid
        ? planStop(wasActive, targetValid, foreground, restoreMode_, source_, current, currentKnown,
            visual_, observed_, mapped_, preArm_)
        : StopRestorePlan{false, {}, false};
    if (plan.move) SetCursorPos(plan.point.x, plan.point.y);
    if (plan.postCursor && targetValid)
      PostMessageW(target_, WM_SETCURSOR, reinterpret_cast<WPARAM>(target_), MAKELPARAM(HTCLIENT, WM_MOUSEMOVE));
    overlay_ = nullptr; target_ = nullptr; pid_ = 0; redrawPending_ = false; warping_ = false;
    restoreMode_ = RestoreMode::Scale; preArm_ = {};
  }
  static bool probe() {
    const RECT src{100, 200, 1380, 920}, dst{0, 0, 1920, 1080};
    const POINT mid = mapPoint(POINT{960, 540}, dst, src);
    const POINT corner = mapPoint(POINT{1919, 1079}, dst, src);
    const POINT reverse = mapPoint(mid, src, dst);
    const RECT letterbox{-1920, 200, 0, 1280};
    const POINT start = mapPoint(POINT{-1920, 200}, letterbox, src);
    const POINT outside = mapPoint(POINT{-2500, 1500}, letterbox, src);
    const RECT cover{0, -60, 1920, 1140}, coverSource{0, 66, 1440, 966};
    const POINT coverTop = mapPoint(POINT{0, 0}, cover, coverSource);
    const POINT coverBottom = mapPoint(POINT{1919, 1079}, cover, coverSource);
    const POINT coverUnseen = mapPoint(POINT{0, 1139}, cover, coverSource);
    CursorTransform unarmed;
    DWORD transparent{}, opaque{}, translucent{}, invalid{};
    const bool alphaOk = alphaPixel(0x00000000, 0x00ffffff, transparent) && transparent == 0 &&
        alphaPixel(0x00123456, 0x00123456, opaque) && opaque == 0xff123456 &&
        alphaPixel(0x00402010, 0x00bf9f8f, translucent) && translucent == 0x80402010 &&
        !alphaPixel(0x00ffffff, 0x00000000, invalid);

    // ------------------------------------------------------- mask conversion
    DWORD mTransparent{}, mBlack{}, mWhite{}, mInvert{};
    const bool maskOk = maskPixel(true, false, mTransparent) && mTransparent == 0 &&
        maskPixel(false, false, mBlack) && mBlack == 0xFF000000u &&
        maskPixel(false, true, mWhite) && mWhite == 0xFFFFFFFFu &&
        maskPixel(true, true, mInvert) && mInvert == 0xFF808080u &&
        scaledHotspot(16, 1.35) == 22 && scaledHotspot(16, 1.0) == 16;

    // Real mask-only cursor built with CreateIconIndirect (hbmColor == NULL),
    // plus the available system monochrome I-beam and crosshair cursors.
    HCURSOR maskCursor = nullptr;
    HBITMAP maskBitmap = nullptr;
    bool realMaskOk = false;
    {
      const int mw = 16, mh = 16;
      BITMAPINFO bmi{};
      bmi.bmiHeader.biSize = sizeof(BITMAPINFOHEADER);
      bmi.bmiHeader.biWidth = mw;
      bmi.bmiHeader.biHeight = mh * 2; // bottom-up DDB-compatible mask (rows stored bottom-up)
      bmi.bmiHeader.biPlanes = 1; bmi.bmiHeader.biBitCount = 1; bmi.bmiHeader.biCompression = BI_RGB;
      void* bits = nullptr;
      HDC screen = GetDC(nullptr);
      maskBitmap = screen ? CreateDIBSection(screen, &bmi, DIB_RGB_COLORS, &bits, nullptr, 0) : nullptr;
      if (screen) ReleaseDC(nullptr, screen);
      if (maskBitmap && bits) {
        const int stride = ((mw + 31) / 32) * 4;
        auto* bytes = static_cast<unsigned char*>(bits);
        memset(bytes, 0, static_cast<size_t>(stride) * mh * 2);
        auto setBit = [&](int x, int y, bool value) {
          if (!value) return;
          bytes[static_cast<size_t>(y) * stride + (x / 8)] |= static_cast<unsigned char>(1u << (7 - (x & 7)));
        };
        for (int y = 0; y < mh; ++y) {
          for (int x = 0; x < mw; ++x) {
            const bool andBit = (x < 8 && y < 8) || (x >= 8 && y >= 8);
            const bool xorBit = (x < 8 && y >= 8) || (x >= 8 && y >= 8);
            // Cursor masks store each half bottom-up, so pre-flip the
            // intended visual row within the 16-row icon height.
            setBit(x, mh + y, andBit);
            setBit(x, y, xorBit);
          }
        }
        GdiFlush();
        ICONINFO info{};
        info.fIcon = FALSE; info.hbmMask = maskBitmap; info.hbmColor = nullptr;
        maskCursor = CreateIconIndirect(&info);
      }
      bool iconMonochrome = false, pixelsOk = false, drawOk = false;
      if (maskCursor) {
        ICONINFO icon{};
        if (GetIconInfo(maskCursor, &icon) && !icon.hbmColor && icon.hbmMask) {
          iconMonochrome = true;
          DWORD pixels[mw * mh]{};
          bool converted = maskOnlyPixels(icon, mw, mh, pixels);
          for (int i = 0; i < mw * mh && converted; ++i) {
            const DWORD alpha = pixels[i] >> 24;
            if (((pixels[i] & 0xff) > alpha) || (((pixels[i] >> 8) & 0xff) > alpha) || (((pixels[i] >> 16) & 0xff) > alpha))
              converted = false;
          }
          // Compare conversion against DrawIconEx's actual visual rendering at
          // native size on black/white backgrounds, recovering true AND/XOR
          // bits per pixel. This pins conversion independent of any DIB
          // orientation quirk in CreateIconIndirect.
          bool renderedOk = converted;
          {
            BITMAPINFO di{};
            di.bmiHeader.biSize = sizeof(BITMAPINFOHEADER);
            di.bmiHeader.biWidth = mw; di.bmiHeader.biHeight = -mh;
            di.bmiHeader.biPlanes = 1; di.bmiHeader.biBitCount = 32; di.bmiHeader.biCompression = BI_RGB;
            HDC screen = GetDC(nullptr);
            HDC bdc = screen ? CreateCompatibleDC(screen) : nullptr;
            HDC wdc = screen ? CreateCompatibleDC(screen) : nullptr;
            void* bb = nullptr; void* wb = nullptr;
            HBITMAP bmpB = screen ? CreateDIBSection(screen, &di, DIB_RGB_COLORS, &bb, nullptr, 0) : nullptr;
            HBITMAP bmpW = screen ? CreateDIBSection(screen, &di, DIB_RGB_COLORS, &wb, nullptr, 0) : nullptr;
            if (bdc && wdc && bmpB && bmpW && bb && wb) {
              HGDIOBJ ob = SelectObject(bdc, bmpB), ow = SelectObject(wdc, bmpW);
              if (ob && ob != HGDI_ERROR && ow && ow != HGDI_ERROR) {
                RECT rect{0, 0, mw, mh};
                FillRect(bdc, &rect, static_cast<HBRUSH>(GetStockObject(BLACK_BRUSH)));
                FillRect(wdc, &rect, static_cast<HBRUSH>(GetStockObject(WHITE_BRUSH)));
                if (DrawIconEx(bdc, 0, 0, maskCursor, mw, mh, 0, nullptr, DI_NORMAL) &&
                    DrawIconEx(wdc, 0, 0, maskCursor, mw, mh, 0, nullptr, DI_NORMAL)) {
                  GdiFlush();
                  const auto* bp = static_cast<const DWORD*>(bb);
                  const auto* wp = static_cast<const DWORD*>(wb);
                  int transparent = 0, black = 0, white = 0, invert = 0;
                  for (int i = 0; i < mw * mh && renderedOk; ++i) {
                    const bool bWhite = (bp[i] & 0x00FFFFFFu) != 0;
                    const bool wWhite = (wp[i] & 0x00FFFFFFu) != 0;
                    const bool andBit = bWhite != wWhite;
                    const bool xorBit = bWhite;
                    DWORD expected{};
                    maskPixel(andBit, xorBit, expected);
                    if (pixels[i] != expected) renderedOk = false;
                    if (andBit && !xorBit) ++transparent;
                    else if (!andBit && !xorBit) ++black;
                    else if (!andBit && xorBit) ++white;
                    else ++invert;
                  }
                  renderedOk = renderedOk && transparent > 0 && black > 0 && white > 0 && invert > 0;
                } else renderedOk = false;
              } else renderedOk = false;
              if (ob && ob != HGDI_ERROR) SelectObject(bdc, ob);
              if (ow && ow != HGDI_ERROR) SelectObject(wdc, ow);
            } else renderedOk = false;
            if (bmpB) DeleteObject(bmpB);
            if (bmpW) DeleteObject(bmpW);
            if (bdc) DeleteDC(bdc);
            if (wdc) DeleteDC(wdc);
            if (screen) ReleaseDC(nullptr, screen);
          }
          pixelsOk = converted && renderedOk;
          if (icon.hbmColor) DeleteObject(icon.hbmColor);
          if (icon.hbmMask) DeleteObject(icon.hbmMask);
        }
        // Draw through the real sprite path so conversion and
        // UpdateLayeredWindow are both exercised with routing active.
        CursorTransform maskTransform;
        maskTransform.active_ = true;
        maskTransform.source_ = RECT{0, 0, 1440, 900};
        maskTransform.viewport_ = RECT{0, 0, 1920, 1080};
        maskTransform.visual_ = POINT{960, 540};
        drawOk = maskTransform.drawSprite(maskCursor, true) && maskTransform.active()
            && maskTransform.sprite_ != nullptr;
        maskTransform.stop();
      }
      realMaskOk = iconMonochrome && pixelsOk && drawOk;
      if (!realMaskOk) std::fprintf(stderr, "mask detail icon=%d pixels=%d draw=%d\n", iconMonochrome, pixelsOk, drawOk);
      bool systemMaskOk = true;
      for (const WORD id : {WORD{32513}, WORD{32515}}) {
        HCURSOR system = LoadCursorW(nullptr, MAKEINTRESOURCEW(id));
        ICONINFO icon{};
        if (system && GetIconInfo(system, &icon)) {
          if (!icon.hbmColor && icon.hbmMask) {
            BITMAP bm{}; int w = 32, h = 32;
            if (GetObjectW(icon.hbmMask, sizeof(bm), &bm) && bm.bmWidth > 0 && bm.bmHeight >= 2) {
              w = (std::min)(static_cast<int>(bm.bmWidth), 128);
              h = (std::min)(static_cast<int>(bm.bmHeight / 2), 128);
            }
            std::vector<DWORD> pixels(static_cast<size_t>(w) * static_cast<size_t>(h));
            systemMaskOk = systemMaskOk && maskOnlyPixels(icon, w, h, pixels.data());
            bool opaqueSeen = false;
            for (const DWORD p : pixels) if ((p >> 24) != 0) { opaqueSeen = true; break; }
            systemMaskOk = systemMaskOk && opaqueSeen;
          }
          if (icon.hbmColor) DeleteObject(icon.hbmColor);
          if (icon.hbmMask) DeleteObject(icon.hbmMask);
        }
      }
      if (!systemMaskOk) std::fprintf(stderr, "mask detail system=0\n");
      realMaskOk = realMaskOk && systemMaskOk;
    }
    if (maskBitmap) DeleteObject(maskBitmap);
    if (maskCursor) DestroyCursor(maskCursor);

    // Forced draw/conversion failures after arm keep the transform active,
    // drop the sprite, and never stop the transform or reset a block.
    bool failureOk = false;
    {
      CursorTransform badSource;
      badSource.active_ = true;
      failureOk = !badSource.drawSprite(reinterpret_cast<HCURSOR>(static_cast<uintptr_t>(1)), true)
          && badSource.active() && badSource.sprite_ == nullptr;
      badSource.stop();
      CursorTransform badConvert;
      badConvert.active_ = true;
      badConvert.source_ = RECT{0, 0, 100, 100};
      badConvert.viewport_ = RECT{0, 0, 200, 200};
      badConvert.shape_ = reinterpret_cast<HCURSOR>(CopyIcon(LoadCursorW(nullptr, MAKEINTRESOURCEW(32512))));
      badConvert.sprite_ = CreateWindowExW(WS_EX_LAYERED, L"STATIC", L"", WS_POPUP, 0, 0, 1, 1, nullptr, nullptr, nullptr, nullptr);
      badConvert.maskOnly_ = true;
      badConvert.width_ = 32; badConvert.height_ = 32; badConvert.sourceWidth_ = 32; badConvert.sourceHeight_ = 32;
      const bool conversionFailed = badConvert.sprite_ && badConvert.shape_ && !badConvert.updateSpriteImage();
      failureOk = failureOk && badConvert.active() && conversionFailed;
      badConvert.stop();
    }

    // ------------------------------------------------------- closed-loop warp
    const RECT motionSource{100, 200, 1380, 920}, motionView{0, 0, 1920, 1080};
    CursorMotion motion{540.0, 300.0, {540, 300}, mapPoint(POINT{540, 300}, motionView, motionSource)};
    const CursorMotion exact = advanceMotion(motion, motion.observed, motionSource, motionView, {});
    const bool exactWarpStill = exact.visual.x == motion.visual.x && exact.visual.y == motion.visual.y;
    const POINT intended = mapPoint(exact.visual, motionView, motionSource);
    const CursorMotion clamped = absorbWarp(exact, POINT{intended.x - 7, intended.y});
    const CursorMotion afterClamp = advanceMotion(clamped, clamped.observed, motionSource, motionView, {});
    const bool clampedWarpNoJump = afterClamp.visual.x == clamped.visual.x && afterClamp.visual.y == clamped.visual.y;
    const CursorMotion reversal = advanceMotion(clamped, POINT{clamped.observed.x - 1, clamped.observed.y},
        motionSource, motionView, {});
    const bool reversalMoves = reversal.visual.x < clamped.visual.x;
    const POINT edge = mapPoint(POINT{motionView.right - 1, motionView.bottom - 1}, motionView, motionSource);
    const bool edgeReachable = edge.x == motionSource.right - 1 && edge.y == motionSource.bottom - 1;
    const RECT negSource{0, 0, 1440, 900}, negView{-200, -200, 1720, 880};
    CursorMotion negMotion{-100.6, -50.6, {-101, -51}, POINT{0, 0}};
    const CursorMotion negStill = advanceMotion(negMotion, POINT{0, 0}, negSource, negView, {});
    const bool negativeRounding = negStill.visual.x == -101 && negStill.visual.y == -51;

    // ------------------------------------------------------- route stop restore
    const RECT restoreSource{100, 200, 1380, 920};
    const POINT currentInside{500, 400}, currentOutside{50, 50};
    const POINT visualPoint{1900, 1000}, observedInside{500, 400}, observedOutside{10, 10},
        mappedInside{300, 300}, preArmPoint{10, 10};
    const StopRestorePlan asrInside = planStop(true, true, true, RestoreMode::Asr, restoreSource,
        currentInside, true, visualPoint, observedOutside, mappedInside, preArmPoint);
    const StopRestorePlan asrObserved = planStop(true, true, true, RestoreMode::Asr, restoreSource,
        currentOutside, true, visualPoint, observedInside, mappedInside, preArmPoint);
    const StopRestorePlan asrMapped = planStop(true, true, true, RestoreMode::Asr, restoreSource,
        currentOutside, true, visualPoint, observedOutside, mappedInside, preArmPoint);
    const StopRestorePlan asrPreArm = planStop(true, true, true, RestoreMode::Asr, restoreSource,
        currentOutside, true, visualPoint, observedOutside, observedOutside, preArmPoint);
    const StopRestorePlan scalePlan = planStop(true, true, true, RestoreMode::Scale, restoreSource,
        currentInside, true, visualPoint, observedInside, mappedInside, preArmPoint);
    const StopRestorePlan asrBackground = planStop(true, true, false, RestoreMode::Asr, restoreSource,
        currentOutside, true, visualPoint, observedInside, mappedInside, preArmPoint);
    const StopRestorePlan scaleBackground = planStop(true, true, false, RestoreMode::Scale, restoreSource,
        currentOutside, true, visualPoint, observedInside, mappedInside, preArmPoint);
    const StopRestorePlan invalidTarget = planStop(true, false, true, RestoreMode::Scale, restoreSource,
        currentOutside, true, visualPoint, observedInside, mappedInside, preArmPoint);
    // ASR never restores to visual_ even when visual is inside the client.
    const StopRestorePlan asrNeverVisual = planStop(true, true, true, RestoreMode::Asr, restoreSource,
        currentOutside, true, observedInside, observedOutside, observedOutside, preArmPoint);
    const bool restoreOk = !asrInside.move && !asrInside.postCursor
        && asrObserved.move && asrObserved.point.x == observedInside.x && asrObserved.point.y == observedInside.y &&
            !asrObserved.postCursor
        && asrMapped.move && asrMapped.point.x == mappedInside.x && asrMapped.point.y == mappedInside.y &&
            !asrMapped.postCursor
        && asrPreArm.move && asrPreArm.point.x == preArmPoint.x && asrPreArm.point.y == preArmPoint.y &&
            !asrPreArm.postCursor
        && scalePlan.move && scalePlan.point.x == visualPoint.x && scalePlan.point.y == visualPoint.y &&
            scalePlan.postCursor
        && !asrBackground.move && !asrBackground.postCursor
        && !scaleBackground.move && !scaleBackground.postCursor
        && !invalidTarget.move && !invalidTarget.postCursor
        && asrNeverVisual.move && asrNeverVisual.point.x == preArmPoint.x &&
            asrNeverVisual.point.y == preArmPoint.y && asrNeverVisual.point.x != observedInside.x &&
            !asrNeverVisual.postCursor;

    // ---------------------------------------------------------- quantisation
    const RECT qSource{0, 0, 1440, 900};
    const RECT qStretch{0, 0, 1920, 1080};
    const RECT qFit{96, 0, 1824, 1080};
    const RECT qCover{0, -60, 1920, 1140};
    const RECT qCoverVisible{0, 0, 1920, 1080};
    const auto worstSourceError = [](const RECT& view, const RECT& band, const RECT& source) {
      double worst = 0.0;
      const LONG vw = view.right - view.left, sw = source.right - source.left;
      for (LONG v = band.left; v < band.right; ++v) {
        const LONG c = transformAxis(v, view.left, vw, source.left, sw);
        worst = (std::max)(worst,
            std::abs(static_cast<double>(v - view.left) * sw / vw - static_cast<double>(c - source.left)));
      }
      const LONG vh = view.bottom - view.top, sh = source.bottom - source.top;
      for (LONG v = band.top; v < band.bottom; ++v) {
        const LONG c = transformAxis(v, view.top, vh, source.top, sh);
        worst = (std::max)(worst,
            std::abs(static_cast<double>(v - view.top) * sh / vh - static_cast<double>(c - source.top)));
      }
      return worst;
    };
    const double quantisationFit = worstSourceError(qFit, qFit, qSource);
    const double quantisationStretch = worstSourceError(qStretch, qStretch, qSource);
    const double quantisationCover = worstSourceError(qCover, qCoverVisible, qSource);
    const bool quantisationOk = quantisationFit <= 0.5 + 1e-9
        && quantisationStretch <= 0.5 + 1e-9 && quantisationCover <= 0.5 + 1e-9;

    // ------------------------------------------------------- edge behavior
    const RECT edgeSource{160, 66, 1760, 966}, edgeView{0, 0, 1920, 1080};
    const bool edgeMapOk =
        mapPoint(POINT{edgeView.left, edgeView.top}, edgeView, edgeSource).x == edgeSource.left &&
        mapPoint(POINT{edgeView.left, edgeView.top}, edgeView, edgeSource).y == edgeSource.top &&
        mapPoint(POINT{edgeView.right - 1, edgeView.bottom - 1}, edgeView, edgeSource).x == edgeSource.right - 1 &&
        mapPoint(POINT{edgeView.right - 1, edgeView.bottom - 1}, edgeView, edgeSource).y == edgeSource.bottom - 1 &&
        mapPoint(POINT{-50, -50}, edgeView, edgeSource).x == edgeSource.left &&
        mapPoint(POINT{edgeView.right + 50, edgeView.bottom + 50}, edgeView, edgeSource).x == edgeSource.right - 1 &&
        mapPoint(POINT{edgeSource.left, edgeSource.top}, edgeSource, edgeView).x == edgeView.left &&
        mapPoint(POINT{edgeSource.left, edgeSource.top}, edgeSource, edgeView).y == edgeView.top &&
        mapPoint(POINT{edgeSource.right - 1, edgeSource.bottom - 1}, edgeSource, edgeView).x == edgeView.right - 1 &&
        mapPoint(POINT{edgeSource.right - 1, edgeSource.bottom - 1}, edgeSource, edgeView).y == edgeView.bottom - 1 &&
        mapPoint(POINT{edgeSource.right + 50, edgeSource.bottom + 50}, edgeSource, edgeView).x == edgeView.right - 1 &&
        mapPoint(POINT{edgeSource.right + 50, edgeSource.bottom + 50}, edgeSource, edgeView).y == edgeView.bottom - 1;
    CursorMotion edgeMotion{1919.0, 1079.0, {1919, 1079},
        mapPoint(POINT{1919, 1079}, edgeView, edgeSource)};
    const CursorMotion overshoot = advanceMotion(edgeMotion,
        POINT{edgeSource.right + 30, edgeSource.bottom + 30}, edgeSource, edgeView, {});
    const POINT overshootMapped = mapPoint(overshoot.visual, edgeView, edgeSource);
    bool edgeStable = edgeMapOk && overshoot.visual.x == edgeView.right - 1 &&
        overshoot.visual.y == edgeView.bottom - 1 &&
        overshootMapped.x == edgeSource.right - 1 && overshootMapped.y == edgeSource.bottom - 1;
    const auto walkEdge = [&](CursorMotion motion, const POINT* points, size_t count) {
      bool stable = true;
      for (size_t i = 0; i < count; ++i) {
        const POINT previous = motion.visual;
        motion = advanceMotion(motion, points[i], edgeSource, edgeView, {});
        const POINT mapped = mapPoint(motion.visual, edgeView, edgeSource);
        if (motion.visual.x < edgeView.left || motion.visual.x > edgeView.right - 1 ||
            motion.visual.y < edgeView.top || motion.visual.y > edgeView.bottom - 1) stable = false;
        if (mapped.x < edgeSource.left || mapped.x > edgeSource.right - 1 ||
            mapped.y < edgeSource.top || mapped.y > edgeSource.bottom - 1) stable = false;
        // Local edge motion must stay local: overshoot clamps at the edge and
        // the next in-bounds sample moves back by at most the scaled step.
        if (std::abs(motion.visual.x - previous.x) > 4 || std::abs(motion.visual.y - previous.y) > 4)
          stable = false;
        motion = absorbWarp(motion, mapped);
      }
      return stable;
    };
    CursorMotion walk = absorbWarp(overshoot, overshootMapped);
    const POINT rightWalk[] = {
        {edgeSource.right - 2, edgeSource.bottom - 1},
        {edgeSource.right - 1, edgeSource.bottom - 1},
        {edgeSource.right + 15, edgeSource.bottom + 15},
        {edgeSource.right - 2, edgeSource.bottom - 1},
        {edgeSource.right - 1, edgeSource.bottom - 1},
        {edgeSource.right + 40, edgeSource.bottom + 40}};
    edgeStable = edgeStable && walkEdge(walk, rightWalk, std::size(rightWalk));
    CursorMotion leftWalk{0.0, 0.0, {0, 0}, mapPoint(POINT{0, 0}, edgeView, edgeSource)};
    const POINT leftPoints[] = {
        {edgeSource.left + 1, edgeSource.top + 1},
        {edgeSource.left, edgeSource.top},
        {edgeSource.left - 15, edgeSource.top - 15},
        {edgeSource.left + 1, edgeSource.top + 1},
        {edgeSource.left, edgeSource.top},
        {edgeSource.left - 40, edgeSource.top - 40}};
    edgeStable = edgeStable && walkEdge(leftWalk, leftPoints, std::size(leftPoints));
    // Cover arm initialization: a source point in the cropped band maps outside
    // the output; arm clamps it into the visible band instead of starting the
    // sprite/pointer in the cropped band and snapping on the first move.
    const RECT coverSource2{240, 66, 1680, 966}, coverView2{0, -60, 1920, 1140}, coverBand2{0, 0, 1920, 1080};
    const POINT croppedInitial = mapPoint(POINT{240, 66}, coverSource2, coverView2);
    const POINT clampedInitial = clampToBand(croppedInitial, coverBand2);
    const POINT clampedMapped = mapPoint(clampedInitial, coverView2, coverSource2);
    const bool armClampOk = croppedInitial.y < coverBand2.top && clampedInitial.y == coverBand2.top &&
        clampedMapped.x == 240 && clampedMapped.y == 111;
    // Sprite tip at the visual image edge stays on that edge even when the
    // sprite window extends off-screen (non-zero hotspot).
    bool spriteEdgeOk = false;
    if (const HCURSOR hand = LoadCursorW(nullptr, MAKEINTRESOURCEW(32649))) {
      CursorTransform edgeTransform;
      edgeTransform.active_ = true;
      edgeTransform.source_ = edgeSource;
      edgeTransform.viewport_ = edgeView;
      edgeTransform.visual_ = POINT{edgeView.right - 1, edgeView.bottom - 1};
      if (edgeTransform.drawSprite(hand, true)) {
        edgeTransform.moveSprite();
        RECT windowRect{};
        if (edgeTransform.sprite_ && GetWindowRect(edgeTransform.sprite_, &windowRect)) {
          spriteEdgeOk = edgeTransform.hotspotX_ > 0 &&
              windowRect.left + edgeTransform.hotspotX_ == edgeTransform.visual_.x &&
              windowRect.top + edgeTransform.hotspotY_ == edgeTransform.visual_.y &&
              edgeTransform.visual_.x == edgeView.right - 1 &&
              edgeTransform.visual_.y == edgeView.bottom - 1;
        }
      }
      edgeTransform.stop();
    }
    const bool edgeOk = edgeStable && armClampOk && spriteEdgeOk;

    const bool geometryOk = mid.x == 740 && mid.y == 560 && corner.x == 1379 && corner.y == 919 && reverse.x == 960 && reverse.y == 540 &&
        start.x == 100 && start.y == 200 && outside.x == 100 && outside.y == 919 &&
        coverTop.x == 0 && coverTop.y == 111 && coverBottom.x == 1439 && coverBottom.y == 920 &&
        coverUnseen.y > coverBottom.y && cover.right - cover.left == 1920 && cover.bottom - cover.top == 1200;
    const bool motionOk = exactWarpStill && clampedWarpNoJump && reversalMoves && edgeReachable;
    const bool unarmedOk = !unarmed.active() && !unarmed.matches(nullptr, nullptr, 0, src, dst) &&
        unarmed.drawSprite(nullptr, false) && !unarmed.drawSprite(nullptr, true) &&
        shouldHandle(true, false, false, true) && !shouldHandle(true, true, false, true) &&
        !shouldHandle(true, false, true, true) && !shouldHandle(true, false, false, false);
    const bool ok = alphaOk && maskOk && realMaskOk && failureOk && geometryOk && motionOk &&
        quantisationOk && negativeRounding && restoreOk && edgeOk && unarmedOk;
    if (!ok) std::fprintf(stderr, "cursor-transform components alpha=%d mask=%d realMask=%d failure=%d geometry=%d motion=%d quant=%d neg=%d restore=%d unarmed=%d\n",
        alphaOk, maskOk, realMaskOk, failureOk, geometryOk, motionOk, quantisationOk, negativeRounding, restoreOk, unarmedOk);
    if (!edgeOk) std::fprintf(stderr, "cursor-transform edge detail: stable=%d arm=%d sprite=%d\n",
        edgeStable, armClampOk, spriteEdgeOk);
    return ok;
  }
};
CursorTransform g_cursorTransform;

// The ASR thumbnail host runs its own window procedure, so it services the
// sprite redraw here instead of through the overlay's proc.
bool cursorTransformRedraw(UINT message) { return g_cursorTransform.handleRedraw(message); }
