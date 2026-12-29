#pragma once

// ASR cursor coordinates are maintained in physical pixels on this helper's
// per-monitor-v2 thread. The OS pointer remains in the game's source client;
// a separate, click-through sprite marks its position in the enlarged view.
class CursorTransform {
  static constexpr wchar_t kSpriteClass[] = L"ArcPowerScaledCursorV1";
  static constexpr UINT kRedraw = WM_APP + 72;
  inline static CursorTransform* current_{};
  HWND overlay_{}, target_{}, sprite_{};
  DWORD pid_{};
  // viewport_ is the image the overlay draws (it may overflow the output when
  // the fill crops); clip_ is the part of it the output can show and therefore
  // the band the sprite and the transformed pointer stay inside.
  RECT source_{}, viewport_{}, clip_{};
  POINT visual_{}, mapped_{};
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
  int width_{32}, height_{32}, hotspotX_{}, hotspotY_{};
  bool active_{}, redrawPending_{}, warping_{};

  static bool valid(const RECT& r) { return r.right > r.left && r.bottom > r.top; }
  static bool contains(const RECT& r, POINT p) { return p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom; }
  static bool shouldHandle(bool active, bool warping, bool injected, bool foreground) {
    return active && !warping && !injected && foreground;
  }
  static LONG transformAxis(LONG value, LONG origin, LONG extent, LONG destinationOrigin, LONG destinationExtent) {
    const auto clamped = (std::clamp)(value - origin, 0L, extent - 1);
    // The sprite tip sits on a whole image pixel while the game consumes a whole
    // client pixel. Round to the nearest destination pixel instead of flooring,
    // which left the forwarded pixel up to one source pixel behind in stretch,
    // then clamp the rounded index into range.
    long long rounded = (static_cast<long long>(clamped) * destinationExtent + extent / 2) / extent;
    rounded = (std::clamp)(rounded, 0LL, static_cast<long long>(destinationExtent) - 1);
    return destinationOrigin + static_cast<LONG>(rounded);
  }
  static POINT mapPoint(POINT p, const RECT& from, const RECT& to) {
    return {transformAxis(p.x, from.left, from.right - from.left, to.left, to.right - to.left),
            transformAxis(p.y, from.top, from.bottom - from.top, to.top, to.bottom - to.top)};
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
    motion.visual = {static_cast<LONG>(motion.preciseX), static_cast<LONG>(motion.preciseY)};
    motion.observed = event;
    return motion;
  }
  // The warp is closed-loop: whatever position it produced becomes the new
  // baseline, so SetCursorPos mismatches are absorbed instead of replayed.
  static CursorMotion absorbWarp(CursorMotion motion, POINT achieved) {
    motion.observed = achieved;
    return motion;
  }
  // Black/white renders recover premultiplied color and alpha. Reject XOR pixels,
  // which cannot be represented by a background-independent alpha sprite.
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
  static LRESULT CALLBACK spriteProc(HWND hwnd, UINT message, WPARAM wparam, LPARAM lparam) {
    if (message == WM_NCHITTEST) return HTTRANSPARENT;
    return DefWindowProcW(hwnd, message, wparam, lparam);
  }
  bool updateSpriteImage() {
    if (!sprite_ || !shape_ || width_ < 1 || height_ < 1) return false;
    BITMAPINFO info{}; info.bmiHeader.biSize = sizeof(BITMAPINFOHEADER);
    info.bmiHeader.biWidth = width_; info.bmiHeader.biHeight = -height_;
    info.bmiHeader.biPlanes = 1; info.bmiHeader.biBitCount = 32; info.bmiHeader.biCompression = BI_RGB;
    HDC screen = GetDC(nullptr); if (!screen) return false;
    HDC blackDC = CreateCompatibleDC(screen), whiteDC = CreateCompatibleDC(screen);
    void *blackBits = nullptr, *whiteBits = nullptr;
    HBITMAP blackBitmap = CreateDIBSection(screen, &info, DIB_RGB_COLORS, &blackBits, nullptr, 0);
    HBITMAP whiteBitmap = CreateDIBSection(screen, &info, DIB_RGB_COLORS, &whiteBits, nullptr, 0);
    bool ok = false;
    if (blackDC && whiteDC && blackBitmap && whiteBitmap && blackBits && whiteBits) {
      HGDIOBJ oldBlack = SelectObject(blackDC, blackBitmap), oldWhite = SelectObject(whiteDC, whiteBitmap);
      if (oldBlack && oldBlack != HGDI_ERROR && oldWhite && oldWhite != HGDI_ERROR) {
        RECT rect{0, 0, width_, height_};
        FillRect(blackDC, &rect, static_cast<HBRUSH>(GetStockObject(BLACK_BRUSH)));
        FillRect(whiteDC, &rect, static_cast<HBRUSH>(GetStockObject(WHITE_BRUSH)));
        if (DrawIconEx(blackDC, 0, 0, shape_, width_, height_, 0, nullptr, DI_NORMAL) &&
            DrawIconEx(whiteDC, 0, 0, shape_, width_, height_, 0, nullptr, DI_NORMAL)) {
          GdiFlush(); auto* blacks = static_cast<DWORD*>(blackBits); auto* whites = static_cast<DWORD*>(whiteBits);
          ok = true;
          for (int i = 0; i < width_ * height_; ++i) {
            DWORD pixel{}; if (!alphaPixel(blacks[i], whites[i], pixel)) { ok = false; break; }
            blacks[i] = pixel;
          }
          if (ok) {
            POINT destination{visual_.x - hotspotX_, visual_.y - hotspotY_}, origin{0, 0};
            SIZE size{width_, height_}; BLENDFUNCTION blend{AC_SRC_OVER, 0, 255, AC_SRC_ALPHA};
            ok = UpdateLayeredWindow(sprite_, screen, &destination, &size, blackDC, &origin, 0, &blend, ULW_ALPHA) != FALSE;
          }
        }
      }
      if (oldBlack && oldBlack != HGDI_ERROR) SelectObject(blackDC, oldBlack);
      if (oldWhite && oldWhite != HGDI_ERROR) SelectObject(whiteDC, oldWhite);
    }
    if (blackBitmap) DeleteObject(blackBitmap); if (whiteBitmap) DeleteObject(whiteBitmap);
    if (blackDC) DeleteDC(blackDC); if (whiteDC) DeleteDC(whiteDC); ReleaseDC(nullptr, screen);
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
  bool drawSprite(HCURSOR source, bool wanted) {
    if (!active_) return !wanted;
    if (!wanted) { dropSprite(); return true; }
    if (!source) return false;
    if (source == shapeSource_ && sprite_) return true;
    HCURSOR copy = reinterpret_cast<HCURSOR>(CopyIcon(source));
    if (!copy) return false;
    if (shape_) DestroyCursor(shape_);
    shape_ = copy; shapeSource_ = source;
    if (!applyShapeMetrics()) { stop(); return false; }
    if (!sprite_ && !createSprite()) { stop(); return false; }
    if (!updateSpriteImage()) { stop(); return false; }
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
    if (!shape_) return false;
    ICONINFO icon{};
    if (!GetIconInfo(shape_, &icon)) return false;
    BITMAP bitmap{}; const HBITMAP image = icon.hbmColor ? icon.hbmColor : icon.hbmMask;
    const bool bitmapValid = image && GetObjectW(image, sizeof(bitmap), &bitmap) && bitmap.bmWidth > 0 && bitmap.bmHeight > 0;
    if (bitmapValid) {
      const int sourceHeight = icon.hbmColor ? bitmap.bmHeight : bitmap.bmHeight / 2;
      const double sx = static_cast<double>(viewport_.right - viewport_.left) / (source_.right - source_.left);
      const double sy = static_cast<double>(viewport_.bottom - viewport_.top) / (source_.bottom - source_.top);
      width_ = (std::clamp)(static_cast<int>(bitmap.bmWidth * sx), 1, 128);
      height_ = (std::clamp)(static_cast<int>(sourceHeight * sy), 1, 128);
      hotspotX_ = static_cast<int>(icon.xHotspot * sx); hotspotY_ = static_cast<int>(icon.yHotspot * sy);
    }
    if (icon.hbmColor) DeleteObject(icon.hbmColor); if (icon.hbmMask) DeleteObject(icon.hbmMask);
    return bitmapValid;
  }
  bool arm(HWND overlay, HWND target, DWORD pid, const RECT& source, const RECT& viewport, const RECT& clip = {}) {
    if (active_) return true;
    const RECT& band = IsRectEmpty(&clip) ? viewport : clip;
    DWORD actual{}; if (!cursorCaptured_ || !overlay || !target || !pid || !valid(source) || !valid(viewport) || !valid(band) ||
        GetForegroundWindow() != target || !GetWindowThreadProcessId(target, &actual) || actual != pid) return false;
    POINT original{}; if (!GetCursorPos(&original)) return false;
    overlay_ = overlay; target_ = target; pid_ = pid; source_ = source; viewport_ = viewport; clip_ = band;
    visual_ = contains(source_, original) ? mapPoint(original, source_, viewport_)
        : contains(band, original) ? original
        : POINT{band.left + (band.right - band.left) / 2, band.top + (band.bottom - band.top) / 2};
    mapped_ = mapPoint(visual_, viewport_, source_);
    preciseX_ = visual_.x; preciseY_ = visual_.y;
    shape_ = capturedShape_; capturedShape_ = nullptr; shapeSource_ = capturedSource_; capturedSource_ = nullptr; cursorCaptured_ = false;
    if (shape_) {
      if (!applyShapeMetrics()) { stop(); return false; }
      if (!createSprite() || !updateSpriteImage()) { stop(); return false; }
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
    DWORD actualPid = 0;
    const bool targetValid = target_ && IsWindow(target_) && GetAncestor(target_, GA_ROOT) == target_ &&
        GetWindowThreadProcessId(target_, &actualPid) && actualPid == pid_;
    if (wasActive && targetValid && GetForegroundWindow() == target_) SetCursorPos(visual_.x, visual_.y);
    if (targetValid && GetForegroundWindow() == target_) PostMessageW(target_, WM_SETCURSOR, reinterpret_cast<WPARAM>(target_), MAKELPARAM(HTCLIENT, WM_MOUSEMOVE));
    overlay_ = nullptr; target_ = nullptr; pid_ = 0; redrawPending_ = false; warping_ = false;
  }
  static bool probe() {
    const RECT src{100, 200, 1380, 920}, dst{0, 0, 1920, 1080};
    const POINT mid = mapPoint(POINT{960, 540}, dst, src);
    const POINT corner = mapPoint(POINT{1919, 1079}, dst, src);
    const POINT reverse = mapPoint(mid, src, dst);
    const RECT letterbox{-1920, 200, 0, 1280};
    const POINT start = mapPoint(POINT{-1920, 200}, letterbox, src);
    const POINT outside = mapPoint(POINT{-2500, 1500}, letterbox, src);
    // Cover geometry: the image overflows the output at y=-60 and only the
    // visible band is drawn, so the transform must map through the image while
    // clamping the pointer to the band.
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

    // ------------------------------------------------------- closed-loop warp
    // The warp target is the mapped client pixel; the baseline is where the
    // pointer actually is. A warp that lands exactly on target is zero motion.
    const RECT motionSource{100, 200, 1380, 920}, motionView{0, 0, 1920, 1080};
    CursorMotion motion{540.0, 300.0, {540, 300}, mapPoint(POINT{540, 300}, motionView, motionSource)};
    const CursorMotion exact = advanceMotion(motion, motion.observed, motionSource, motionView, {});
    const bool exactWarpStill = exact.visual.x == motion.visual.x && exact.visual.y == motion.visual.y;
    // A real warp that an external writer clamps 7 px short must not replay as
    // -7 px of motion when the landing event arrives.
    const POINT intended = mapPoint(exact.visual, motionView, motionSource);
    const CursorMotion clamped = absorbWarp(exact, POINT{intended.x - 7, intended.y});
    const CursorMotion afterClamp = advanceMotion(clamped, clamped.observed, motionSource, motionView, {});
    const bool clampedWarpNoJump = afterClamp.visual.x == clamped.visual.x && afterClamp.visual.y == clamped.visual.y;
    // One count back from the clamp must move the sprite on the first event.
    const CursorMotion reversal = advanceMotion(clamped, POINT{clamped.observed.x - 1, clamped.observed.y},
        motionSource, motionView, {});
    const bool reversalMoves = reversal.visual.x < clamped.visual.x;
    // The sprite may rest on the last image row/column (the band clamp is not
    // changed); the mapped tip is then the last client row/column.
    const POINT edge = mapPoint(POINT{motionView.right - 1, motionView.bottom - 1}, motionView, motionSource);
    const bool edgeReachable = edge.x == motionSource.right - 1 && edge.y == motionSource.bottom - 1;

    // ---------------------------------------------------------- quantisation
    // Rounding must leave the forwarded client pixel within 0.5 source px of
    // the sprite tip's exact position, for each fill. These are the same three
    // geometries ThumbnailPointerMap::fill produces for a 1440x900 source.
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

    return alphaOk && mid.x == 740 && mid.y == 560 && corner.x == 1379 && corner.y == 919 && reverse.x == 960 && reverse.y == 540 &&
        start.x == 100 && start.y == 200 && outside.x == 100 && outside.y == 919 &&
        coverTop.x == 0 && coverTop.y == 111 && coverBottom.x == 1439 && coverBottom.y == 920 &&
        coverUnseen.y > coverBottom.y && cover.right - cover.left == 1920 && cover.bottom - cover.top == 1200 &&
        exactWarpStill && clampedWarpNoJump && reversalMoves && edgeReachable &&
        quantisationOk &&
        !unarmed.active() && !unarmed.matches(nullptr, nullptr, 0, src, dst) &&
        // An unarmed transform draws nothing and never claims otherwise: the
        // sprite is a drawing only, so routing cannot depend on it.
        unarmed.drawSprite(nullptr, false) && !unarmed.drawSprite(nullptr, true) &&
        shouldHandle(true, false, false, true) && !shouldHandle(true, true, false, true) &&
        !shouldHandle(true, false, true, true) && !shouldHandle(true, false, false, false);
  }
};
CursorTransform g_cursorTransform;

// The ASR thumbnail host runs its own window procedure, so it services the
// sprite redraw here instead of through the overlay's proc.
bool cursorTransformRedraw(UINT message) { return g_cursorTransform.handleRedraw(message); }
