#pragma once

#include <windows.h>
#include <dwmapi.h>
#include <dxgi1_2.h>
#include <wrl/client.h>
#include "ArcPower.CursorTransform.h"
#include <algorithm>
#include <atomic>
#include <chrono>
#include <cstdint>
#include <cstring>
#include <mutex>
#include <thread>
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

// A 1x1 transparent cursor for the whole process. While the block owns the
// pointer the host installs this instead of the game's shape, and the enlarged
// sprite is the only visible pointer. It is installed only while the sprite is
// drawn (see ThumbnailCursorFrame) and never through SetCursor(nullptr): a null
// cursor reports CURSOR_SUPPRESSED and would make the desktop state disagree
// with the answer the game gave.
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

// The game's own reply to WM_SETCURSOR is the only authority for whether it
// wants a pointer. TRUE means its handler installed a cursor for this position;
// FALSE means it left the default (or none) in place. The host's blank keeps
// GetCursorInfo reporting CURSOR_SHOWING with a live handle in both states, so
// the global pointer state can never distinguish a game that draws an arrow from
// one that hides its pointer: only this reply can.
struct ThumbnailCursorAnswer { bool answered; bool wantsPointer; };

// Ask synchronously with a bounded timeout. The async SendNotifyMessageW path
// cannot return the answer, and an unbounded send would let a busy game stall
// the host loop.
ThumbnailCursorAnswer thumbnailAskCursor(HWND game, LPARAM detail, DWORD timeoutMs = 50) {
  if (!game) return {false, false};
  DWORD_PTR reply = 0;
  if (!SendMessageTimeoutW(game, WM_SETCURSOR, reinterpret_cast<WPARAM>(game), detail,
          SMTO_ABORTIFHUNG | SMTO_BLOCK, timeoutMs, &reply))
    return {false, false};
  return {true, reply != 0};
}

// GetCursorInfo reports three different states, and only one of them is a
// shape:
//   hidden        flags==0 and no handle: the game called SetCursor(nullptr);
//   uninformative CURSOR_SUPPRESSED, a null handle, or this host's own blank:
//                 no evidence about the shape the game is drawing;
//   shape         a live, non-blank shape the game installed.
// Collapsing hidden and uninformative into one nullptr is what made a hidden
// pointer leave the last sprite (a spinner) on screen forever.
enum class ThumbnailShapeKind { Hidden, Uninformative, Shape };
struct ThumbnailCursorSample {
  ThumbnailShapeKind kind{ThumbnailShapeKind::Uninformative};
  HCURSOR shape{};
};
ThumbnailCursorSample thumbnailCursorSample(DWORD flags, HCURSOR cursor, HCURSOR blank) {
  if (flags == 0 && !cursor) return {ThumbnailShapeKind::Hidden, nullptr};
  if (flags == CURSOR_SHOWING && cursor && cursor != blank)
    return {ThumbnailShapeKind::Shape, cursor};
  return {ThumbnailShapeKind::Uninformative, nullptr};
}

// One decision, both halves. Masking the hardware pointer is only legitimate
// while the sprite replaces it: hiding it with nothing drawn would leave the
// user without any pointer at all, so sprite and blank always agree.
struct ThumbnailCursorFrame { bool sprite; bool blank; };
ThumbnailCursorFrame thumbnailCursorFrame(ThumbnailCursorAnswer answer, HCURSOR shape, HCURSOR blank) {
  const bool sprite = answer.answered && answer.wantsPointer && shape && shape != blank;
  return {sprite, sprite};
}

// What the host installs for one frame. A frame's blank implies its sprite, so
// there is no "hidden pointer with nothing drawn" installation.
enum class ThumbnailHostCursor { Blank, Restore };
ThumbnailHostCursor thumbnailHostCursor(ThumbnailCursorFrame frame) {
  return frame.blank ? ThumbnailHostCursor::Blank : ThumbnailHostCursor::Restore;
}

// Input routing is a property of the block, not of the cursor decision. A game
// that answers WM_SETCURSOR FALSE wants no pointer drawn; that says nothing
// about whether we should intercept and map the mouse. The two are therefore
// decided separately: ThumbnailCursorFrame only ever decides the sprite and the
// blank, and ThumbnailInputState only ever decides the hit-test bit.
enum class ThumbnailInputState {
  Active,        // the block is routing input over an eligible foreground target
  NoTarget,      // no eligible game window or output to route to
  Stopped,       // the block stopped or its host window was destroyed
  CaptureLost,   // the block lost the pointer it maps input from
  NotForeground, // the game window is not the foreground window
};

// Click-through is reserved for these states and nothing else. While Active the
// host is the window under the pointer, so a click inside its region always
// lands on the host and never on the window beneath it.
bool thumbnailInputClickThrough(ThumbnailInputState state) {
  return state != ThumbnailInputState::Active;
}

// The conditions the state is derived from. None of them is a cursor answer:
// nothing here can change because the game stopped drawing a pointer.
struct ThumbnailInputConditions {
  bool running;    // the ASR block is still requested (not stopped)
  bool host;       // the host window exists
  bool target;     // an eligible game window and output were resolved
  bool foreground; // that window is the foreground window
  bool capture;    // the block still holds the pointer it maps input from
};
ThumbnailInputState thumbnailInputState(const ThumbnailInputConditions& c) {
  if (!c.running || !c.host) return ThumbnailInputState::Stopped;
  if (!c.target) return ThumbnailInputState::NoTarget;
  if (!c.foreground) return ThumbnailInputState::NotForeground;
  if (!c.capture) return ThumbnailInputState::CaptureLost;
  return ThumbnailInputState::Active;
}

// WS_EX_TRANSPARENT is what makes a window invisible to hit testing, so setting
// it while active is exactly the click-through regression this route must not
// have. Active clears it; every inactive state sets it.
LONG_PTR thumbnailInputExStyle(LONG_PTR base, ThumbnailInputState state) {
  const LONG_PTR transparent = WS_EX_TRANSPARENT;
  return thumbnailInputClickThrough(state) ? (base | transparent) : (base & ~transparent);
}

// WindowFromPoint's decision for one overlapping pair. A click-through window is
// skipped, so the point goes to the window beneath it; otherwise the host is the
// window under the pointer. hostRegion is the map's hit region, which makeHost
// installs as the window region.
struct ThumbnailHitTest { bool host; bool below; };
ThumbnailHitTest thumbnailHitTest(bool clickThrough, bool insideRegion) {
  const bool host = insideRegion && !clickThrough;
  return {host, !host};
}

// Forward input for as long as the block is routing. The flag is the block's
// state, never a cursor frame: whether the game draws a pointer says nothing
// about whether this host intercepts the mouse.
bool thumbnailForwardsInput(bool routing, UINT message) {
  return routing && message >= WM_MOUSEFIRST && message <= WM_MOUSELAST;
}

// The block's cursor belief. A timed-out question is not evidence, so it keeps
// the last answer. A hidden pointer clears the cached shape so no sprite can
// outlive it; an uninformative sample keeps the last shape, so the sprite
// survives games whose SetCursor this host cannot observe.
class ThumbnailCursorAuthority {
  ThumbnailCursorAnswer answer_{};
  HCURSOR shape_{};
 public:
  void observe(ThumbnailCursorAnswer answer, ThumbnailCursorSample sample) {
    if (!answer.answered) return; // a timed-out question is not evidence
    answer_ = answer;
    if (sample.kind == ThumbnailShapeKind::Hidden) shape_ = nullptr;
    else if (sample.kind == ThumbnailShapeKind::Shape) shape_ = sample.shape;
  }
  ThumbnailCursorFrame frame(HCURSOR blank) const { return thumbnailCursorFrame(answer_, shape_, blank); }
  HCURSOR shape() const { return shape_; }
  void clear() { answer_ = {}; shape_ = nullptr; }
};

// The game question runs on its own thread. The host window procedure must
// never call SendMessageTimeout: WM_SETCURSOR arrives per mouse move on the
// thread that also pumps the LL mouse hook, so a 50 ms stall there is felt as
// input lag. This worker asks with the same bound, samples the shape and
// publishes the whole observation under a monotonic revision; the host applies
// the newest observation on its next tick.
class ThumbnailCursorAsker {
 public:
  struct Observation {
    unsigned long long revision{};
    ThumbnailCursorAnswer answer{};
    ThumbnailCursorSample sample{};
  };
 private:
  static constexpr DWORD kTimeoutMs = 50;
  static constexpr unsigned kPollMs = 200; // five questions a second
  static constexpr unsigned kTickMs = 5;
  std::thread thread_;
  std::atomic<bool> stop_{false};
  std::atomic<bool> requested_{false};
  std::atomic<HWND> target_{nullptr};
  std::atomic<LPARAM> detail_{0};
  HCURSOR blank_{};
  mutable std::mutex mutex_;
  Observation published_{};
  unsigned long long revision_{};
  std::thread::id workerId_{};
  void publish(ThumbnailCursorAnswer answer, ThumbnailCursorSample sample) {
    std::lock_guard<std::mutex> lock(mutex_);
    published_.revision = ++revision_;
    published_.answer = answer;
    published_.sample = sample;
  }
  ThumbnailCursorSample sampleShape() const {
    CURSORINFO info{sizeof(info)};
    if (!GetCursorInfo(&info)) return {};
    return thumbnailCursorSample(info.flags, info.hCursor, blank_);
  }
  void run() {
    {
      std::lock_guard<std::mutex> lock(mutex_);
      workerId_ = std::this_thread::get_id();
    }
    auto due = std::chrono::steady_clock::now();
    while (!stop_.load()) {
      const auto now = std::chrono::steady_clock::now();
      const bool wake = requested_.exchange(false);
      if (now >= due || wake) {
        due = now + std::chrono::milliseconds(kPollMs);
        const HWND window = target_.load();
        const LPARAM detail = detail_.load();
        if (!window) {
          // Nothing to ask means nothing to draw: the pointer belongs to the
          // game or to the desktop.
          publish({true, false}, {});
        } else {
          const ThumbnailCursorAnswer answer = thumbnailAskCursor(window, detail, kTimeoutMs);
          if (answer.answered) publish(answer, sampleShape());
          else publish(answer, {}); // timeout: the host ignores it
        }
      }
      std::this_thread::sleep_for(std::chrono::milliseconds(kTickMs));
    }
  }
 public:
  ThumbnailCursorAsker() = default;
  ThumbnailCursorAsker(const ThumbnailCursorAsker&) = delete;
  ThumbnailCursorAsker& operator=(const ThumbnailCursorAsker&) = delete;
  ~ThumbnailCursorAsker() { stop(); }
  bool start(HCURSOR blank) {
    if (thread_.joinable()) return true;
    blank_ = blank;
    stop_ = false;
    requested_ = false;
    {
      std::lock_guard<std::mutex> lock(mutex_);
      published_ = {};
      revision_ = 0;
      workerId_ = {};
    }
    thread_ = std::thread([this] { run(); });
    return thread_.joinable();
  }
  void stop() {
    stop_ = true;
    if (thread_.joinable()) thread_.join();
  }
  bool started() const { return thread_.joinable(); }
  std::thread::id workerId() const {
    std::lock_guard<std::mutex> lock(mutex_);
    return workerId_;
  }
  void setTarget(HWND window, LPARAM detail) { target_ = window; detail_ = detail; }
  void requestAsk() { requested_ = true; }
  Observation latestObservation() const {
    std::lock_guard<std::mutex> lock(mutex_);
    return published_;
  }
};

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
  // Routing input and drawing a pointer are independent decisions: this flag is
  // the block's, and ThumbnailCursorFrame below is the game's answer.
  bool routing_{};
  ThumbnailCursorFrame frame_{}, appliedFrame_{};
  // The OS pointer is warped into the game's client while the transform runs,
  // so the host must read it instead of re-mapping its own post-warp lParam.
  bool warpedPointer_{};
  // The game's own answer, asked on every forwarded cursor message and polled
  // while the block runs. Intent comes from here, never from GetCursorInfo: our
  // blank keeps the global pointer showing in every state. The question itself
  // runs on ThumbnailCursorAsker; the host thread only applies its newest
  // observation.
  ThumbnailCursorAuthority cursor_{};
  ThumbnailCursorAsker cursorAsker_;
  unsigned long long appliedObservationRevision_{};
  HWND cursorAskTarget_{};
  HCURSOR arrow_{LoadCursorW(nullptr, MAKEINTRESOURCEW(32512))};
  HCURSOR blank_{thumbnailBlankCursor()};
  RECT outputBounds_{};
  ThumbnailFill fill_{ThumbnailFill::Stretch};
  ThumbnailFill appliedFill_{ThumbnailFill::Stretch};
  static constexpr wchar_t className_[] = L"ArcPowerThumbnailAsrHostV1";
  // Never answer WM_SETCURSOR without installing a cursor: a consumed message
  // that sets nothing leaves the game's last shape (a wait cursor) stuck on
  // screen while DefWindowProc never runs. This procedure never waits on the
  // game: it requests a fresh observation from the worker and answers from the
  // last frame that was actually applied, which the next tick refreshes.
  LRESULT setCursor(HWND h, UINT msg, LPARAM detail) {
    if (LOWORD(detail) != HTCLIENT) {
      // Off the hit region the host no longer owns the pointer: give the arrow
      // back and let DefWindowProc apply the class cursor.
      releaseBlank();
      return DefWindowProcW(h, msg, reinterpret_cast<WPARAM>(h), detail);
    }
    requestCursorAsk(detail);
    applyHostCursor(appliedFrame_);
    return TRUE;
  }
  // Queue the question; the worker owns the bounded SendMessageTimeout. The
  // target is the child under the physical hotspot, which is the child whose
  // answer the system would act on without this host.
  void requestCursorAsk(LPARAM detail) {
    if (!cursorAsker_.started()) return;
    cursorAsker_.setTarget(cursorTarget(true), detail);
    cursorAsker_.requestAsk();
  }
  // The window whose handler decides the cursor for this position. While the
  // block owns the pointer the system would ask the child under the hotspot; a
  // hotspot outside the mapped image has no recipient, which is the same answer
  // as FALSE (release and restore). While the game owns the pointer the hotspot
  // is in the game's own client, so mapping it through the image would query an
  // unrelated child: ask the game's own window instead.
  HWND cursorTarget(bool mapped) const {
    if (mapped) return cursorRecipient();
    if (source_ && GetForegroundWindow() == source_ && windowBelongsToGame(source_, source_, pid_)) return source_;
    return nullptr;
  }
  // The single place that installs the mask. A frame's blank always implies its
  // sprite, so no path can hide the pointer while drawing nothing.
  void applyHostCursor(const ThumbnailCursorFrame& frame) {
    appliedFrame_ = frame;
    if (thumbnailHostCursor(frame) == ThumbnailHostCursor::Blank && blank_) { SetCursor(blank_); return; }
    releaseBlank();
  }
  // Only replace a cursor this host installed, or restore a missing one; never
  // clobber a shape the game set afterwards. Answering TRUE with nothing set is
  // exactly the stale-shape case this avoids.
  void releaseBlank() {
    const HCURSOR current = GetCursor();
    if (current && current != blank_) return;
    SetCursor(arrow_ ? arrow_ : LoadCursorW(nullptr, MAKEINTRESOURCEW(32512)));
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
    if (self && self->routing_) {
      if (m == WM_CAPTURECHANGED && self->gesture_.recipient()) self->clearInput();
      if (thumbnailForwardsInput(self->routing_, m)) return self->mouse(h, m, w, l);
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
    // The question itself is asked on ThumbnailCursorAsker on a modest interval
    // (so a menu closing with a still mouse is still noticed) and whenever the
    // window procedure requests one. Here we only publish the current target and
    // apply the newest observation, so this thread never waits on the game.
    if (cursorAsker_.started()) {
      const HWND target = cursorTarget(true);
      if (target != cursorAskTarget_ || !appliedObservationRevision_) {
        cursorAskTarget_ = target;
        cursorAsker_.setTarget(target, MAKELPARAM(HTCLIENT, WM_MOUSEMOVE));
        cursorAsker_.requestAsk();
      }
      const ThumbnailCursorAsker::Observation observation = cursorAsker_.latestObservation();
      if (observation.revision && observation.revision != appliedObservationRevision_) {
        appliedObservationRevision_ = observation.revision;
        cursor_.observe(observation.answer, observation.sample);
      }
    }
    frame_ = cursor_.frame(blank_);
    // Routing is the block's decision and the cursor frame is the game's. Being
    // here means the host exists over an eligible foreground window, so this is
    // the one state that must never carry the hit-test bit, whatever the game
    // answered about drawing a pointer.
    if (!routeInput(ThumbnailInputState::Active)) return false;
    // A non-activating background host can lose a button-up outside its
    // region. Retire that gesture instead of pinning future input to a child.
    // The blank is still re-asserted: a game that re-sets its own shape must
    // not leave it stuck over the enlargement.
    if (!gesture_.recipient() && appliedFrame_.sprite == frame_.sprite) {
      applyHostCursor(frame_);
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
    // Never switch the drawn cursor between the two edges of a hardware click:
    // keep the applied frame, which still pairs the blank with the sprite.
    if (pressed) { applyHostCursor(appliedFrame_); return true; }
    // Only the drawing changes here. A gesture that spans the change keeps its
    // recipient and its held buttons: routing does not follow the sprite.
    applyHostCursor(frame_);
    return true;
  }
  // Applies the routing decision and remembers it for the message gate. The only
  // caller with anything but Active is teardown: click-through exists so a
  // stopping block does not hold the pointer, never so an active one can drop it.
  bool routeInput(ThumbnailInputState state) {
    if (!applyInputState(host_, state)) return false;
    routing_ = !thumbnailInputClickThrough(state);
    return true;
  }
  void warn(const char* message) {
    const auto now = Clock::now();
    if (now >= nextWarning_) { warning(message); nextWarning_ = now + std::chrono::seconds(5); }
  }
  bool destroyHost() {
    // Stop asking before the target state is torn down; the worker may be in a
    // bounded SendMessageTimeout, so this waits at most that timeout.
    cursorAsker_.stop();
    appliedObservationRevision_ = 0;
    cursorAskTarget_ = nullptr;
    // Restore the arrow before the host stops being the window under the
    // pointer; otherwise our blank would outlive the block.
    releaseBlank();
    cursor_.clear(); warpedPointer_ = false; frame_ = appliedFrame_ = {};
    if (host_) {
      // The block is stopping: this is the only inactive state in which the
      // hit-test bit is set, and the host is hidden and destroyed immediately
      // afterwards. A failure here cannot leave a click-through window behind.
      routing_ = false;
      applyInputState(host_, ThumbnailInputState::Stopped);
      clearInput();
    }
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
    // No WS_EX_TRANSPARENT: this window's whole purpose is to be the window
    // under the pointer and map what it receives.
    host_=CreateWindowExW(hostBaseExStyle(),className_,L"",WS_POPUP,mi.rcMonitor.left,mi.rcMonitor.top,mi.rcMonitor.right-mi.rcMonitor.left,mi.rcMonitor.bottom-mi.rcMonitor.top,nullptr,nullptr,wc.hInstance,this);
    if(!host_ || !SetLayeredWindowAttributes(host_,0,255,LWA_ALPHA) || !SetWindowDisplayAffinity(host_,WDA_NONE)) return false;
    DWORD aff=~0u; if(!GetWindowDisplayAffinity(host_,&aff) || aff!=WDA_NONE) return false;
    // The block is active as soon as this host exists, so input is intercepted
    // from the first frame. The game's cursor answer is not consulted here: it
    // decides the sprite, never the hit test.
    if(!routeInput(ThumbnailInputState::Active)) return false;
    if(!SetWindowPos(host_,HWND_TOPMOST,mi.rcMonitor.left,mi.rcMonitor.top,mi.rcMonitor.right-mi.rcMonitor.left,mi.rcMonitor.bottom-mi.rcMonitor.top,SWP_NOACTIVATE|SWP_SHOWWINDOW) || GetForegroundWindow()!=source) return false;
    HRESULT hr=DwmRegisterThumbnail(host_,source,&thumbnail_); if(FAILED(hr)||!thumbnail_) return false;
    SIZE sz{}; if(FAILED(DwmQueryThumbnailSourceSize(thumbnail_,&sz)) || sz.cx<=0 || sz.cy<=0) return false;
    // One geometry: DWM's destination, the host's input region, the message map
    // and the sprite all come from the same fill of the same rectangles.
    pointer_ = ThumbnailPointerMap::fill(fill_, mi.rcMonitor, client);
    appliedFill_ = fill_;
    // The game question runs on a worker from the first frame; the host thread
    // never blocks on it. Ask immediately instead of waiting for the first poll.
    cursorAsker_.start(blank_);
    cursorAskTarget_ = cursorTarget(true);
    cursorAsker_.setTarget(cursorAskTarget_, MAKELPARAM(HTCLIENT, WM_MOUSEMOVE));
    cursorAsker_.requestAsk();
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
  // The style every ASR host window is created with. The click-through bit is
  // absent by construction: only applyInputState may set it, and only for an
  // inactive state.
  static DWORD hostBaseExStyle() {
    return WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_LAYERED;
  }
  // The single place that writes the hit-test bit. Public so the probe can drive
  // a real host window through every state without a game.
  static bool applyInputState(HWND host, ThumbnailInputState state) {
    if (!host) return false;
    SetLastError(ERROR_SUCCESS);
    const LONG_PTR style = GetWindowLongPtrW(host, GWL_EXSTYLE);
    if (!style && GetLastError() != ERROR_SUCCESS) return false;
    const LONG_PTR desired = thumbnailInputExStyle(style, state);
    if (desired == style) return true;
    SetLastError(ERROR_SUCCESS);
    if (!SetWindowLongPtrW(host, GWL_EXSTYLE, desired) && GetLastError() != ERROR_SUCCESS) return false;
    return SetWindowPos(host, nullptr, 0, 0, 0, 0,
        SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED) != FALSE;
  }
  ~ThumbnailAsrRuntime(){ resetCommand(); }
  void reset() { resetCommand(); revision_=0; invalidRevision_=false; }
  HWND host() const { return host_; }
  HWND gameWindow() const { return source_; }
  const ThumbnailPointerMap& map() const { return pointer_; }
  RECT clientRect() const { return client_; }
  // The sprite is the game's decision and the only thing it decides: routing is
  // the block's state and never reads this.
  bool sprite() const { return frame_.sprite; }
  HCURSOR gameCursor() const { return cursor_.shape(); }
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
