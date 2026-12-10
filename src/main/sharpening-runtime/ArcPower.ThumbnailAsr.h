#pragma once

#include <windows.h>
#include <dwmapi.h>
#include <dxgi1_2.h>
#include <wrl/client.h>
#include "ArcPower.CursorTransform.h"
#include <algorithm>
#include <chrono>
#include <cstdint>
#include <cstring>
#include <vector>
#include <utility>

// How the game's client image fills the output. One geometry drives the DWM
// destination, the host hit region, the message map and the enlarged pointer
// sprite, so the fill mode belongs to that geometry:
//   fit     letterboxed, today's behaviour (1.2x for 1440x900 into 1080p);
//   stretch the whole output, sx=4/3 and sy=6/5 for 1440x900 -> 1920x1080,
//           11.1% anisotropy, no bars;
//   cover   one uniform 4/3 scale, a 1920x1200 image at y=-60, so client rows
//           [45,855) are the visible band.
enum class ThumbnailFill { Fit, Stretch, Cover };

// Every rectangle is a physical screen pixel rectangle. DWM and the input
// window take the same image rectangle translated to host-local coordinates.
// Rectangles are half-open; sample pixel centres rather than rounding both
// edges down. visible is output intersect image: equal to the image unless
// cover crops it.
struct ThumbnailPointerMap {
  ThumbnailFill mode{ThumbnailFill::Fit};
  RECT output{}, source{}, image{}, visible{};
  // Image pixels per source pixel. Fit and cover are uniform, stretch is not.
  double scaleX{1.0}, scaleY{1.0};
  static ThumbnailPointerMap fill(ThumbnailFill mode, RECT output, RECT source) {
    ThumbnailPointerMap map;
    map.mode = mode; map.output = output; map.source = source;
    const LONG ow = output.right-output.left, oh = output.bottom-output.top;
    const LONG sw = source.right-source.left, sh = source.bottom-source.top;
    if (ow <= 0 || oh <= 0 || sw <= 0 || sh <= 0) return map;
    LONG w{}, h{}, x{}, y{};
    if (mode == ThumbnailFill::Stretch) {
      w = ow; h = oh; x = output.left; y = output.top;
    } else if (mode == ThumbnailFill::Cover) {
      // One uniform scale that fills the output: the image overflows the axis
      // the source aspect cannot match, and is centred, so it is cropped
      // instead of letterboxed.
      if (1LL*ow*sh >= 1LL*oh*sw) {
        w = ow; h = (std::max)(1L, LONG((2LL*ow*sh+sw)/(2LL*sw)));
      } else {
        h = oh; w = (std::max)(1L, LONG((2LL*oh*sw+sh)/(2LL*sh)));
      }
      x = output.left+(ow-w)/2; y = output.top+(oh-h)/2;
    } else {
      w = ow; h = oh;
      if (1LL*ow*sh > 1LL*oh*sw) w = (std::max)(1L, LONG(1LL*oh*sw/sh));
      else h = (std::max)(1L, LONG(1LL*ow*sh/sw));
      x = output.left+(ow-w)/2; y = output.top+(oh-h)/2;
    }
    map.image = {x,y,x+w,y+h};
    RECT overlap{(std::max)(output.left,x),(std::max)(output.top,y),
                 (std::min)(output.right,x+w),(std::min)(output.bottom,y+h)};
    if (overlap.right > overlap.left && overlap.bottom > overlap.top) map.visible = overlap;
    map.scaleX = double(w)/sw; map.scaleY = double(h)/sh;
    return map;
  }
  static ThumbnailPointerMap fit(RECT output, RECT source) {
    return fill(ThumbnailFill::Fit, output, source);
  }
  // The host takes input over the whole output once the image covers it, and
  // only over the visible band while cover crops.
  RECT hitRegion() const { return mode == ThumbnailFill::Stretch ? output : visible; }
  static LONG sample(LONG pixel, LONG from, LONG to) {
    return LONG((2LL*pixel+1)*to/(2LL*from));
  }
  bool toClient(POINT hotspot, POINT& client, bool captured = false) const {
    // Points outside the visible band were never drawn: reject them instead of
    // reporting the cropped image row a clamped click would have hit.
    if (!PtInRect(&visible, hotspot)) {
      if (!captured || IsRectEmpty(&visible)) return false;
      hotspot.x = (std::clamp)(hotspot.x, visible.left, visible.right-1);
      hotspot.y = (std::clamp)(hotspot.y, visible.top, visible.bottom-1);
    }
    client = {sample(hotspot.x-image.left, image.right-image.left, source.right-source.left),
              sample(hotspot.y-image.top, image.bottom-image.top, source.bottom-source.top)};
    return true;
  }
  POINT toImage(POINT client) const {
    return {image.left+sample(client.x, source.right-source.left, image.right-image.left),
            image.top+sample(client.y, source.bottom-source.top, image.bottom-image.top)};
  }
};

bool thumbnailSystemPointerVisible(DWORD flags, HCURSOR cursor) {
  return flags == CURSOR_SHOWING && cursor != nullptr;
}

// Keep the event-time hotspot all the way to the queued LPARAM. In particular
// do not substitute GetCursorPos() while input is waiting to be dispatched.
template<class ReadBounds, class ResolveRecipient>
bool thumbnailMouseEvent(const ThumbnailPointerMap& map, POINT hotspot, bool captured,
    HWND game, DWORD pid, UINT msg, WPARAM keys, ReadBounds read, ResolveRecipient resolve, MouseEvent& event) {
  POINT client{};
  if (!map.toClient(hotspot, client, captured)) return false;
  RECT live{};
  if (!read(live) || !EqualRect(&map.source, &live)) return false;
  POINT point{live.left + client.x, live.top + client.y};
  const bool wheel = msg == WM_MOUSEWHEEL || msg == WM_MOUSEHWHEEL;
  HWND target = resolve(client, point, wheel);
  if (!target || !read(live) || !EqualRect(&map.source, &live)) return false;
  event = {target, msg, keys, MAKELPARAM(point.x, point.y), false, game, pid, true};
  return true;
}

// The warped-pointer route. While the block is active the OS pointer itself
// sits in the game's client, so the game's own GetCursorPos poll returns the
// same position this event carries. Mapping that post-warp hotspot through the
// image again would apply the transform twice, so the client point is used
// directly and only the recipient conversion remains.
template<class ReadBounds, class ResolveRecipient>
bool thumbnailMouseEventAtClient(const ThumbnailPointerMap& map, POINT client,
    HWND game, DWORD pid, UINT msg, WPARAM keys, ReadBounds read, ResolveRecipient resolve, MouseEvent& event) {
  RECT live{};
  if (!read(live) || !EqualRect(&map.source, &live)) return false;
  POINT point{live.left + client.x, live.top + client.y};
  const bool wheel = msg == WM_MOUSEWHEEL || msg == WM_MOUSEHWHEEL;
  HWND target = resolve(client, point, wheel);
  if (!target || !read(live) || !EqualRect(&map.source, &live)) return false;
  event = {target, msg, keys, MAKELPARAM(point.x, point.y), false, game, pid, true};
  return true;
}

// A 1x1 transparent cursor for the whole process. The host must install a real
// cursor while the block is active: SetCursor(nullptr) would make GetCursorInfo
// report the pointer as hidden, which is the very signal that flips the host to
// WS_EX_TRANSPARENT and stops forwarding. A visible blank hides the game's
// shape without changing that signal.
HCURSOR thumbnailBlankCursor() {
  static HCURSOR blank = [] {
    BITMAPINFO mask{};
    mask.bmiHeader.biSize = sizeof(BITMAPINFOHEADER);
    mask.bmiHeader.biWidth = 1; mask.bmiHeader.biHeight = 1;
    mask.bmiHeader.biPlanes = 1; mask.bmiHeader.biBitCount = 1;
    HDC screen = GetDC(nullptr);
    if (!screen) return static_cast<HCURSOR>(nullptr);
    void* andBits = nullptr; void* xorBits = nullptr;
    HBITMAP andBitmap = CreateDIBSection(screen, &mask, DIB_RGB_COLORS, &andBits, nullptr, 0);
    HBITMAP xorBitmap = CreateDIBSection(screen, &mask, DIB_RGB_COLORS, &xorBits, nullptr, 0);
    HCURSOR created = nullptr;
    if (andBitmap && xorBitmap && andBits && xorBits) {
      // AND=1 keeps the screen, XOR=0 changes nothing: fully transparent.
      memset(andBits, 0xff, 4); memset(xorBits, 0, 4);
      ICONINFO info{};
      info.fIcon = FALSE; info.hbmMask = andBitmap; info.hbmColor = xorBitmap;
      created = CreateIconIndirect(&info);
    }
    if (andBitmap) DeleteObject(andBitmap);
    if (xorBitmap) DeleteObject(xorBitmap);
    ReleaseDC(nullptr, screen);
    return created;
  }();
  return blank;
}

// One GetCursorInfo sample, classified. The host's own blank is not evidence
// about the game: reading it as "visible" would keep forwarding through a menu
// the game hid, and reading it as "hidden" would stop forwarding. A suppressed
// or null cursor is the game's own hide; any other handle is its shape.
struct ThumbnailCursorObservation { bool known; bool visible; HCURSOR shape; };
ThumbnailCursorObservation thumbnailObserveCursor(DWORD flags, HCURSOR cursor, HCURSOR blank, bool previousVisible) {
  if (flags == CURSOR_SHOWING && blank && cursor == blank) return {false, previousVisible, nullptr};
  const bool visible = flags == CURSOR_SHOWING && cursor != nullptr;
  return {true, visible, visible ? cursor : nullptr};
}

// While the mapped game is the recipient the host installs its own blank;
// otherwise it puts the game's own shape back, including "no cursor".
enum class ThumbnailHostCursor { Blank, GameCursor };
ThumbnailHostCursor thumbnailHostCursor(bool interactive) {
  return interactive ? ThumbnailHostCursor::Blank : ThumbnailHostCursor::GameCursor;
}

class ThumbnailGesture {
  struct Slot { MouseEvent held{}; HWND previousDown{}; };
  Slot slots_[std::size(kButtonMessages)]{};
 public:
  HWND recipient() const {
    for (const auto& s : slots_) if (s.held.target) return s.held.target;
    return nullptr;
  }
  bool record(MouseEvent& event, bool wantsDouble) {
    const auto* edge = buttonEdge(event.message, event.wparam);
    if (edge) {
      auto& slot = slots_[edge - kButtonMessages];
      if (event.message == edge->up) {
        if (slot.held.target != event.target) return false; // late up after reconciliation
        slot.held = {};
      } else {
        if (event.message == edge->twice && (!wantsDouble || slot.previousDown != event.target))
          event.message = edge->down;
        slot.held = event;
        slot.previousDown = event.target;
      }
    }
    if (edge || event.message == WM_MOUSEMOVE)
      for (auto& s : slots_) if (s.held.target == event.target) s.held.lparam = event.lparam;
    return true;
  }
  template<class Emit>
  void reconcile(WPARAM currentKeys, Emit emit) {
    for (size_t i = 0; i < std::size(slots_); ++i) {
      const auto& b = kButtonMessages[i];
      auto& held = slots_[i].held;
      if (!held.target || (currentKeys & b.key)) continue;
      MouseEvent up = held;
      up.message = b.up; up.wparam = MAKEWPARAM(currentKeys, b.xbutton);
      held = {};
      emit(up); // original HWND/PID and last point in that recipient's client
    }
  }
};

// DWM owns composition. No D3D device, duplication surface or presentation loop.
class ThumbnailAsrRuntime {
  using Clock = std::chrono::steady_clock;
  HWND host_{};
  HTHUMBNAIL thumbnail_{};
  bool classRegistered_{};
  HANDLE process_{};
  DWORD pid_{};
  FILETIME created_{};
  unsigned long long expectedCreation_{};
  HWND source_{};
  HWND associatedSource_{};
  HMONITOR monitor_{};
  RECT window_{}, client_{};
  DXGI_ADAPTER_DESC1 adapter_{};
  DXGI_OUTPUT_DESC output_{};
  unsigned long long revision_{};
  Clock::time_point nextOutputCheck_{};
  Clock::time_point nextWarning_{};
  Clock::time_point nextHostAttempt_{};
  bool cleanupRetryPending_{};
  bool invalidRevision_{};
  ThumbnailPointerMap pointer_{};
  ThumbnailGesture gesture_;
  bool interactive_{};
  // The OS pointer is warped into the game's client while the transform runs,
  // so the host must read it instead of re-mapping its own post-warp lParam.
  bool warpedPointer_{};
  // The last observation of the game's own cursor. Our blank is not evidence
  // about the game, so it must never be read as "the game shows a cursor".
  bool pointerVisible_{};
  HCURSOR arrow_{LoadCursorW(nullptr, MAKEINTRESOURCEW(32512))};
  HCURSOR blank_{thumbnailBlankCursor()};
  // Unknown until the host has seen the game's own cursor state once: "no
  // cursor" must never be invented before the game asks for it.
  HCURSOR gameCursor_{};
  bool gameCursorKnown_{};
  RECT outputBounds_{};
  ThumbnailFill fill_{ThumbnailFill::Stretch};
  ThumbnailFill appliedFill_{ThumbnailFill::Stretch};
  static constexpr wchar_t className_[] = L"ArcPowerThumbnailAsrHostV1";
  // Never answer WM_SETCURSOR without installing a cursor: a consumed message
  // that sets nothing leaves the game's last shape (a wait cursor) stuck on
  // screen while DefWindowProc never runs. The mapped game window still gets
  // the decision, including games that call SetCursor(nullptr) for mouse-look.
  LRESULT setCursor(HWND h, UINT msg, LPARAM detail) {
    if (LOWORD(detail) != HTCLIENT) {
      // Off the hit region the host no longer owns the pointer: give the arrow
      // back and let DefWindowProc apply the class cursor.
      releaseBlank();
      return DefWindowProcW(h, msg, reinterpret_cast<WPARAM>(h), detail);
    }
    if (HWND target = cursorRecipient())
      SendNotifyMessageW(target, msg, reinterpret_cast<WPARAM>(target), detail);
    // Re-assert the blank after forwarding: a game that re-sets its own shape
    // is replaced again on the next cursor message, and a game that hid its
    // cursor keeps its own "none" while the host is click-through.
    if (thumbnailHostCursor(interactive_) == ThumbnailHostCursor::Blank && blank_) SetCursor(blank_);
    else if (gameCursorKnown_) SetCursor(gameCursor_);
    else SetCursor(arrow_);
    return TRUE;
  }
  // Only replace a cursor this host installed; never clobber a shape the game
  // set afterwards.
  void releaseBlank() {
    if (!blank_ || GetCursor() != blank_) return;
    SetCursor(arrow_);
  }
  static LRESULT CALLBACK windowProc(HWND h, UINT m, WPARAM w, LPARAM l) {
    if (m == WM_NCCREATE) SetWindowLongPtrW(h, GWLP_USERDATA,
        reinterpret_cast<LONG_PTR>(reinterpret_cast<CREATESTRUCTW*>(l)->lpCreateParams));
    auto* self = reinterpret_cast<ThumbnailAsrRuntime*>(GetWindowLongPtrW(h, GWLP_USERDATA));
    // The host services the enlarged pointer sprite's redraw with its own pump.
    if (cursorTransformRedraw(m)) return 0;
    if (m == WM_CLOSE) { ShowWindow(h, SW_HIDE); return 0; }
    if (m == WM_MOUSEACTIVATE) return MA_NOACTIVATE;
    if (m == WM_SETCURSOR) return self ? self->setCursor(h, m, l) : DefWindowProcW(h, m, w, l);
    if (self && self->interactive_) {
      if (m == WM_CAPTURECHANGED && self->gesture_.recipient()) self->clearInput();
      if (m >= WM_MOUSEFIRST && m <= WM_MOUSELAST) return self->mouse(h, m, w, l);
    }
    return DefWindowProcW(h, m, w, l);
  }
  void clearInput() {
    gesture_ = {};
    if (source_) g_mouseDispatcher.clearAndRelease(source_, pid_);
    if (host_ && GetCapture() == host_) ReleaseCapture();
  }
  HWND resolveRecipient(POINT client, POINT& point, bool wheel) const {
    // Choose a child in the helper's physical coordinate space, then convert
    // exactly once to that recipient's DPI space. Wheels take screen lParams.
    LPARAM unused{};
    HWND target = gesture_.recipient();
    if (!target) target = childInputTarget(source_, MAKELPARAM(client.x, client.y), unused);
    if (!windowBelongsToGame(target, source_, pid_)) return nullptr;
    if (!PhysicalToLogicalPointForPerMonitorDPI(target, &point)) return nullptr;
    const auto previous = SetThreadDpiAwarenessContext(GetWindowDpiAwarenessContext(target));
    if (!previous) return nullptr;
    const bool converted = wheel || ScreenToClient(target, &point);
    SetThreadDpiAwarenessContext(previous);
    return converted ? target : nullptr;
  }
  bool mappedEvent(POINT hotspot, UINT msg, WPARAM keys, MouseEvent& event) const {
    if (!(source_ == GetForegroundWindow() && windowBelongsToGame(source_, source_, pid_))) return false;
    const auto read = [this](RECT& r) { return clientBounds(source_, r); };
    const auto resolve = [this](POINT c, POINT& p, bool wheel) { return resolveRecipient(c, p, wheel); };
    if (warpedPointer_) {
      // Same source of truth as the SCALE path: the physical pointer inside the
      // game's client, never the host's post-warp lParam.
      POINT cursor{};
      if (!GetCursorPos(&cursor) || !ScreenToClient(source_, &cursor)) return false;
      return thumbnailMouseEventAtClient(pointer_, cursor, source_, pid_, msg, keys, read, resolve, event);
    }
    return thumbnailMouseEvent(pointer_, hotspot, gesture_.recipient() != nullptr, source_, pid_, msg, keys,
        read, resolve, event);
  }
  HWND cursorRecipient() const {
    POINT hotspot{};
    MouseEvent mapped{};
    return GetCursorPos(&hotspot) && mappedEvent(hotspot, WM_SETCURSOR, 0, mapped) ? mapped.target : nullptr;
  }
  void reconcile(WPARAM keys) {
    gesture_.reconcile(keys, [](MouseEvent up) { g_mouseDispatcher.enqueue(up); });
    if (!gesture_.recipient() && GetCapture() == host_) ReleaseCapture();
  }
  LRESULT mouse(HWND host, UINT msg, WPARAM keys, LPARAM pos) {
    POINT hotspot{GET_X_LPARAM(pos), GET_Y_LPARAM(pos)};
    if (msg != WM_MOUSEWHEEL && msg != WM_MOUSEHWHEEL && !ClientToScreen(host, &hotspot)) return 0;
    const auto* edge = buttonEdge(msg, keys);
    if (gesture_.recipient()) {
      // Use the re-entry message's own button mask before picking its child.
      // A new down for an already-held button also proves we missed an up.
      WPARAM state = LOWORD(keys);
      if (edge) state = msg == edge->up ? state | edge->key : state & ~WPARAM(edge->key);
      reconcile(state);
    }
    MouseEvent event{};
    if (!mappedEvent(hotspot, msg, keys, event)) return 0;
    const bool wasHeld = gesture_.recipient() != nullptr;
    const bool wantsDouble = edge && msg == edge->twice && (GetClassLongPtrW(event.target, GCL_STYLE) & CS_DBLCLKS);
    if (!gesture_.record(event, wantsDouble)) return 0;
    if (!wasHeld && gesture_.recipient()) SetCapture(host);
    g_mouseDispatcher.enqueue(event);
    if (wasHeld && !gesture_.recipient() && GetCapture() == host) ReleaseCapture();
    return edge && edge->xbutton ? TRUE : 0;
  }
  bool syncPointerMode() {
    CURSORINFO cursor{sizeof(cursor)};
    if (!GetCursorInfo(&cursor)) return false;
    // A game shape is fresh evidence (a spinner that became an arrow), a
    // suppressed or null cursor is the game's own hide, and our blank is
    // neither: it keeps the last real observation.
    const ThumbnailCursorObservation observed = thumbnailObserveCursor(cursor.flags, cursor.hCursor, blank_, pointerVisible_);
    if (observed.known) {
      gameCursor_ = observed.shape;
      gameCursorKnown_ = true;
      if (observed.visible) g_cursorTransform.noteShape(observed.shape);
    }
    const bool visible = observed.visible;
    // A non-activating background host can lose a button-up outside its
    // region. Retire that gesture instead of pinning future input to a child.
    // Nothing else changes here, but the blank is still re-asserted: a game
    // that re-sets its own shape must not leave it stuck over the enlargement.
    if (!gesture_.recipient() && interactive_ == visible && pointerVisible_ == visible) {
      if (interactive_ && blank_) SetCursor(blank_);
      return true;
    }
    WPARAM pressed{};
    const bool swapped = GetSystemMetrics(SM_SWAPBUTTON) != 0;
    for (const auto& b : kButtonMessages) {
      UINT vk = b.vk;
      if (swapped && b.bit == kLeft) vk = VK_RBUTTON;
      if (swapped && b.bit == kRight) vk = VK_LBUTTON;
      if (GetAsyncKeyState(vk) & 0x8000) pressed |= b.key;
    }
    const WPARAM modifiers = ((GetAsyncKeyState(VK_CONTROL) & 0x8000) ? MK_CONTROL : 0)
        | ((GetAsyncKeyState(VK_SHIFT) & 0x8000) ? MK_SHIFT : 0);
    reconcile(pressed | modifiers);
    const bool modeChanged = interactive_ != visible;
    pointerVisible_ = visible;
    if (!modeChanged) {
      // Re-assert our blank after the game re-sets its cursor. While the game
      // hides its own cursor nothing is installed: that is the game's pointer.
      if (interactive_ && blank_) SetCursor(blank_);
      return true;
    }
    // Never switch recipients between the two edges of a hardware click.
    if (pressed) return true;
    // When the game hides its system cursor, leave relative / raw mouse-look
    // and software cursors to the game. Do not synthesize a second pointer.
    if (!visible) gesture_ = {}; // all ups queued; do not erase them on a mode change
    const LONG_PTR style = GetWindowLongPtrW(host_, GWL_EXSTYLE);
    SetLastError(ERROR_SUCCESS);
    if (!SetWindowLongPtrW(host_, GWL_EXSTYLE, visible ? style & ~WS_EX_TRANSPARENT : style | WS_EX_TRANSPARENT)
        && GetLastError() != ERROR_SUCCESS) return false;
    interactive_ = visible;
    if (interactive_ && blank_) SetCursor(blank_);
    return SetWindowPos(host_, nullptr, 0, 0, 0, 0,
        SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED) != FALSE;
  }
  void warn(const char* message) {
    const auto now = Clock::now();
    if (now >= nextWarning_) { warning(message); nextWarning_ = now + std::chrono::seconds(5); }
  }
  bool destroyHost() {
    // Restore the arrow before the host stops being the window under the
    // pointer; otherwise our blank would outlive the block.
    releaseBlank();
    pointerVisible_ = false; gameCursor_ = nullptr; gameCursorKnown_ = false; warpedPointer_ = false;
    if (host_) { interactive_ = false; clearInput(); }
    if (host_ && IsWindow(host_)) ShowWindow(host_, SW_HIDE);
    if (thumbnail_) {
      HRESULT hr = DwmUnregisterThumbnail(thumbnail_);
      if (FAILED(hr)) hr = DwmUnregisterThumbnail(thumbnail_);
      if (FAILED(hr)) { warn("ASR cleanup failed; retrying safely"); cleanupRetryPending_=true; nextHostAttempt_=Clock::now()+std::chrono::milliseconds(500); return false; }
      else thumbnail_ = nullptr;
    }
    if (host_) { if (!DestroyWindow(host_)) { warn("ASR cleanup failed; retrying safely"); cleanupRetryPending_=true; nextHostAttempt_=Clock::now()+std::chrono::milliseconds(500); return false; } host_ = nullptr; }
    if (classRegistered_) { if (!UnregisterClassW(className_, GetModuleHandleW(nullptr))) { warn("ASR cleanup failed; retrying safely"); cleanupRetryPending_=true; nextHostAttempt_=Clock::now()+std::chrono::milliseconds(500); return false; } classRegistered_ = false; }
    cleanupRetryPending_=false;
    return true;
  }
  void clearTarget() {
    const bool cleaned=destroyHost(); source_ = nullptr; monitor_ = nullptr; window_ = {}; client_ = {};
    ZeroMemory(&adapter_, sizeof(adapter_)); ZeroMemory(&output_, sizeof(output_));
  }
  void resetCommand() { clearTarget(); if(process_) { CloseHandle(process_); process_=nullptr; } pid_=0; associatedSource_=nullptr; expectedCreation_=0; }
  bool processAlive() const {
    if (!process_ || WaitForSingleObject(process_, 0) != WAIT_TIMEOUT) return false;
    FILETIME c{}, e{}, k{}, u{};
    return GetProcessTimes(process_, &c, &e, &k, &u) && c.dwLowDateTime == created_.dwLowDateTime && c.dwHighDateTime == created_.dwHighDateTime;
  }
  static BOOL CALLBACK findForeground(HWND h, LPARAM lp) {
    auto* pair = reinterpret_cast<std::pair<DWORD, HWND*>*>(lp);
    DWORD owner{}; GetWindowThreadProcessId(h, &owner);
    if (owner == pair->first && GetAncestor(h, GA_ROOT) == h && IsWindowVisible(h) && !IsIconic(h)) {
      *pair->second = h;
      return FALSE;
    }
    return TRUE;
  }
  bool findSource(DWORD pid, HWND& hwnd) {
    hwnd = nullptr;
    HWND fg = GetForegroundWindow(); DWORD owner{}; GetWindowThreadProcessId(fg, &owner);
    if (owner == pid && GetAncestor(fg, GA_ROOT) == fg) hwnd = fg;
    else { std::pair<DWORD, HWND*> p{pid, &hwnd}; EnumWindows(findForeground, reinterpret_cast<LPARAM>(&p)); }
    return hwnd && GetForegroundWindow() == hwnd;
  }
  static bool sameSession(DWORD pid) {
    DWORD a{}, b{}; return ProcessIdToSessionId(pid, &a) && ProcessIdToSessionId(GetCurrentProcessId(), &b) && a == b;
  }
  static bool clientBounds(HWND source, RECT& cr) {
    if (!GetClientRect(source, &cr)) return false;
    SetLastError(ERROR_SUCCESS);
    return MapWindowPoints(source, nullptr, reinterpret_cast<POINT*>(&cr), 2) != 0 || GetLastError() == ERROR_SUCCESS;
  }
  bool geometry(HWND source, RECT& wr, RECT& cr, HMONITOR& mon) {
    if (!GetWindowRect(source, &wr) || !clientBounds(source, cr)) return false;
    if (cr.right<=cr.left || cr.bottom<=cr.top) return false;
    mon = MonitorFromWindow(source, MONITOR_DEFAULTTONULL);
    MONITORINFO mi{sizeof(mi)};
    if (!mon || !GetMonitorInfoW(mon,&mi) || cr.left<mi.rcMonitor.left || cr.top<mi.rcMonitor.top || cr.right>mi.rcMonitor.right || cr.bottom>mi.rcMonitor.bottom) return false;
    if (cr.right-cr.left >= mi.rcMonitor.right-mi.rcMonitor.left || cr.bottom-cr.top >= mi.rcMonitor.bottom-mi.rcMonitor.top) return false;
    return true;
  }
  bool outputFor(HMONITOR mon, DXGI_OUTPUT_DESC& od, DXGI_ADAPTER_DESC1& ad) {
    Microsoft::WRL::ComPtr<IDXGIFactory1> f;
    if (FAILED(CreateDXGIFactory1(IID_PPV_ARGS(&f)))) return false;
    for (UINT ai=0;;++ai) {
      Microsoft::WRL::ComPtr<IDXGIAdapter1> a; HRESULT hr=f->EnumAdapters1(ai,&a); if(hr==DXGI_ERROR_NOT_FOUND) break; if(FAILED(hr)) return false;
      DXGI_ADAPTER_DESC1 d{}; if(FAILED(a->GetDesc1(&d))) return false; if(d.VendorId!=0x8086) continue;
      for(UINT oi=0;;++oi) {
        Microsoft::WRL::ComPtr<IDXGIOutput> o; hr=a->EnumOutputs(oi,&o); if(hr==DXGI_ERROR_NOT_FOUND) break; if(FAILED(hr)) return false;
        DXGI_OUTPUT_DESC x{}; if(FAILED(o->GetDesc(&x))) return false;
        if(x.Monitor==mon && x.AttachedToDesktop) { od=x; ad=d; return true; }
      }
    }
    return false;
  }
  bool outputEligible() {
    DXGI_OUTPUT_DESC od{}; DXGI_ADAPTER_DESC1 ad{};
    if(!outputFor(monitor_,od,ad) || ad.AdapterLuid.HighPart!=adapter_.AdapterLuid.HighPart || ad.AdapterLuid.LowPart!=adapter_.AdapterLuid.LowPart ||
       _wcsicmp(od.DeviceName,output_.DeviceName)!=0 || od.Rotation!=output_.Rotation || !EqualRect(&od.DesktopCoordinates,&output_.DesktopCoordinates)) return false;
    UINT32 pc{},mc{}; if(GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS,&pc,&mc)!=ERROR_SUCCESS || !pc) return false;
    std::vector<DISPLAYCONFIG_PATH_INFO> paths(pc); std::vector<DISPLAYCONFIG_MODE_INFO> modes(mc);
    if(QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS,&pc,paths.data(),&mc,modes.data(),nullptr)!=ERROR_SUCCESS) return false;
    for(UINT32 i=0;i<pc;i++) {
      auto& t=paths[i].targetInfo;
      if(t.adapterId.HighPart!=ad.AdapterLuid.HighPart || t.adapterId.LowPart!=ad.AdapterLuid.LowPart) continue;
      DISPLAYCONFIG_SOURCE_DEVICE_NAME n{}; n.header.type=DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME; n.header.size=sizeof(n); n.header.adapterId=paths[i].sourceInfo.adapterId; n.header.id=paths[i].sourceInfo.id;
      if(DisplayConfigGetDeviceInfo(&n.header)!=ERROR_SUCCESS) return false;
      if(_wcsicmp(n.viewGdiDeviceName,od.DeviceName)!=0) continue;
      DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO c{}; c.header.type=DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO; c.header.size=sizeof(c); c.header.adapterId=t.adapterId; c.header.id=t.id;
      return DisplayConfigGetDeviceInfo(&c.header)==ERROR_SUCCESS && !c.advancedColorEnabled;
    }
    return false;
  }
  bool makeHost(HWND source, HMONITOR mon, const RECT& client) {
    MONITORINFO mi{sizeof(mi)}; if(!GetMonitorInfoW(mon,&mi)) return false;
    WNDCLASSEXW wc = hostClass();
    if(!RegisterClassExW(&wc)) { if(GetLastError()!=ERROR_CLASS_ALREADY_EXISTS) return false; }
    classRegistered_=true;
    DWORD ex=WS_EX_TOPMOST|WS_EX_NOACTIVATE|WS_EX_TRANSPARENT|WS_EX_TOOLWINDOW|WS_EX_LAYERED;
    host_=CreateWindowExW(ex,className_,L"",WS_POPUP,mi.rcMonitor.left,mi.rcMonitor.top,mi.rcMonitor.right-mi.rcMonitor.left,mi.rcMonitor.bottom-mi.rcMonitor.top,nullptr,nullptr,wc.hInstance,this);
    if(!host_ || !SetLayeredWindowAttributes(host_,0,255,LWA_ALPHA) || !SetWindowDisplayAffinity(host_,WDA_NONE)) return false;
    DWORD aff=~0u; if(!GetWindowDisplayAffinity(host_,&aff) || aff!=WDA_NONE) return false;
    if(!SetWindowPos(host_,HWND_TOPMOST,mi.rcMonitor.left,mi.rcMonitor.top,mi.rcMonitor.right-mi.rcMonitor.left,mi.rcMonitor.bottom-mi.rcMonitor.top,SWP_NOACTIVATE|SWP_SHOWWINDOW) || GetForegroundWindow()!=source) return false;
    HRESULT hr=DwmRegisterThumbnail(host_,source,&thumbnail_); if(FAILED(hr)||!thumbnail_) return false;
    SIZE sz{}; if(FAILED(DwmQueryThumbnailSourceSize(thumbnail_,&sz)) || sz.cx<=0 || sz.cy<=0) return false;
    // One geometry: DWM's destination, the host's input region, the message map
    // and the sprite all come from the same fill of the same rectangles.
    pointer_ = ThumbnailPointerMap::fill(fill_, mi.rcMonitor, client);
    appliedFill_ = fill_;
    outputBounds_ = mi.rcMonitor;
    RECT destination = pointer_.image;
    OffsetRect(&destination, -mi.rcMonitor.left, -mi.rcMonitor.top);
    RECT region = pointer_.hitRegion();
    OffsetRect(&region, -mi.rcMonitor.left, -mi.rcMonitor.top);
    HRGN hit = CreateRectRgnIndirect(&region);
    if (!hit) return false;
    if (!SetWindowRgn(host_, hit, TRUE)) { DeleteObject(hit); return false; }
    DWM_THUMBNAIL_PROPERTIES p{}; p.dwFlags=DWM_TNP_RECTDESTINATION|DWM_TNP_OPACITY|DWM_TNP_VISIBLE|DWM_TNP_SOURCECLIENTAREAONLY;
    p.rcDestination=destination; p.opacity=255;p.fVisible=TRUE;p.fSourceClientAreaOnly=TRUE;
    return SUCCEEDED(DwmUpdateThumbnailProperties(thumbnail_,&p)) && SUCCEEDED(DwmFlush()) && IsWindowVisible(host_);
  }
 public:
  static WNDCLASSEXW hostClass() {
    WNDCLASSEXW wc{sizeof(wc)};
    wc.style = CS_DBLCLKS; wc.lpfnWndProc = windowProc; wc.hInstance = GetModuleHandleW(nullptr);
    // A class cursor is required so DefWindowProc can never fall back to a host
    // with no shape; the ASR blank and the sprite replace it while the block is
    // active, and the arrow is what WM_SETCURSOR restores off the region.
    wc.hCursor = LoadCursorW(nullptr, MAKEINTRESOURCEW(32512));
    wc.lpszClassName = className_;
    return wc;
  }
  ~ThumbnailAsrRuntime(){ resetCommand(); }
  void reset() { resetCommand(); revision_=0; invalidRevision_=false; }
  HWND host() const { return host_; }
  HWND gameWindow() const { return source_; }
  const ThumbnailPointerMap& map() const { return pointer_; }
  RECT clientRect() const { return client_; }
  bool interactive() const { return interactive_; }
  bool visiblePointer() const { return pointerVisible_; }
  HCURSOR gameCursor() const { return gameCursor_; }
  void setWarpedPointer(bool warped) { warpedPointer_ = warped; }
  void setFillMode(ThumbnailFill fill) { fill_ = fill; }
  bool tick(DWORD pid, unsigned long long revision, unsigned long long expectedCreation) {
    if(revision!=revision_) { resetCommand(); revision_=revision; expectedCreation_=expectedCreation; invalidRevision_=false; }
    if(thumbnail_ && appliedFill_!=fill_ && !destroyHost()) return false;
    if(cleanupRetryPending_) {
      if(Clock::now()<nextHostAttempt_) return false;
      if(!destroyHost()) return false;
    }
    if(!pid || invalidRevision_) { clearTarget(); return false; }
    if(!expectedCreation || expectedCreation_!=expectedCreation) { clearTarget(); invalidRevision_=true; warn("ASR requires a valid bound process creation time"); return false; }
    HWND source{};
    if(!process_) {
      process_=OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION|SYNCHRONIZE,FALSE,pid); pid_=pid;
      FILETIME exit{},kernel{},user{};
      if(!process_ || !GetProcessTimes(process_,&created_,&exit,&kernel,&user)) { resetCommand(); invalidRevision_=true; warn("ASR could not bind process identity"); return false; }
      const unsigned long long actualCreation=(static_cast<unsigned long long>(created_.dwHighDateTime)<<32)|created_.dwLowDateTime;
      if(actualCreation!=expectedCreation_) { resetCommand(); invalidRevision_=true; warn("ASR process identity did not match the supplied creation time"); return false; }
    }
    if(pid_!=pid || !processAlive()) { clearTarget(); invalidRevision_=true; warn("ASR process identity ended; waiting for a new command"); return false; }
    if(!sameSession(pid) || !findSource(pid,source)) { destroyHost(); source_=nullptr; warn("ASR is waiting for the exact foreground window and eligible output"); return false; }
    if(associatedSource_ && associatedSource_!=source) {
      if(!destroyHost()) return false;
      source_=nullptr;
      associatedSource_=source;
      nextHostAttempt_=Clock::now()+std::chrono::milliseconds(500);
      warn("ASR foreground window changed; revalidating before reconnecting");
      return false;
    }
    if(!associatedSource_) associatedSource_=source;
    RECT wr{},cr{}; HMONITOR mon{};
    if(!geometry(source,wr,cr,mon)) { clearTarget(); warn("ASR source window is not fully eligible"); return false; }
    bool changed=source_!=source || monitor_!=mon || !EqualRect(&wr,&window_) || !EqualRect(&cr,&client_);
    if(changed && !destroyHost()) return false;
    if(!thumbnail_) {
      if(Clock::now()<nextHostAttempt_) return false;
      source_=source; monitor_=mon; window_=wr; client_=cr;
      if(!outputFor(mon,output_,adapter_) || !outputEligible()) { clearTarget(); nextHostAttempt_=Clock::now()+std::chrono::milliseconds(500); warn("ASR requires an attached Intel SDR output"); return false; }
      if(!makeHost(source,mon,cr)) { destroyHost(); nextHostAttempt_=Clock::now()+std::chrono::milliseconds(500); warn("ASR DWM thumbnail setup failed"); return false; }
      nextOutputCheck_=Clock::now()+std::chrono::milliseconds(250);
    } else if(Clock::now()>=nextOutputCheck_) {
      nextOutputCheck_=Clock::now()+std::chrono::milliseconds(250);
      if(!outputEligible()) { clearTarget(); nextHostAttempt_=Clock::now()+std::chrono::milliseconds(500); warn("ASR output eligibility changed"); return false; }
    }
    if(GetForegroundWindow()!=source || !IsWindowVisible(host_) || IsIconic(host_)) { clearTarget(); return false; }
    if (!syncPointerMode()) { clearTarget(); warn("ASR pointer setup failed"); return false; }
    return true;
  }
};
