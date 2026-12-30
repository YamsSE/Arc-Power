#pragma once

#include <windows.h>
#include <dwmapi.h>
#include <dxgi1_2.h>
#include <wrl/client.h>
#include "ArcPower.CursorTransform.h"
#include <algorithm>
#include <atomic>
#include <chrono>
#include <condition_variable>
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
  // ASR host input/visible region: the whole visible image plus the source
  // client, so a warped OS pointer inside the game client never lands outside
  // the host window even when a fit/cover source overlaps a bar or cropped band.
  RECT asrHostRegion(const RECT& sourceClient) const {
    const RECT region = hitRegion();
    return {(std::min)(region.left, sourceClient.left), (std::min)(region.top, sourceClient.top),
            (std::max)(region.right, sourceClient.right), (std::max)(region.bottom, sourceClient.bottom)};
  }
  static LONG sample(LONG pixel, LONG from, LONG to) {
    if (from <= 0 || to <= 0) return 0;
    const long long value = (2LL * pixel + 1) * to / (2LL * from);
    return static_cast<LONG>((std::clamp)(value, 0LL, static_cast<long long>(to) - 1));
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

// 1x1 transparent cursor handles. The host installs one of these while the
// block owns the pointer, in Sprite mode together with the enlarged sprite and
// in Hidden mode with no sprite. Never installed through SetCursor(nullptr).
HCURSOR createThumbnailBlankCursor() {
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
}
HCURSOR thumbnailBlankCursor() {
  static HCURSOR blank = createThumbnailBlankCursor();
  return blank;
}
HCURSOR thumbnailBlankCursorAlt() {
  static HCURSOR alt = createThumbnailBlankCursor();
  return alt;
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

// The displayed pointer policy is three-mode: Sprite (blank + scaled sprite),
// Hidden (blank, no sprite, routing continues), and VisibleFallback (neither
// blank nor sprite; no decision yet or a sprite draw failure). blank() is true
// iff a blank must be installed.
struct ThumbnailCursorFrame {
  bool sprite{};
  bool hidden{};
  bool blank() const { return sprite || hidden; }
  bool visibleFallback() const { return !sprite && !hidden; }
};

// What the host installs for one displayed frame after drawing. Sprite needs
// its draw to succeed first; Hidden installs only the blank. Draw failure
// downgrades to VisibleFallback before this is evaluated.
struct ThumbnailHostCommit { bool installBlank; bool permit; };
ThumbnailHostCommit thumbnailHostCommit(ThumbnailCursorFrame frame, HCURSOR shape, HCURSOR blank, bool drawn) {
  const bool spriteReady = frame.sprite && !frame.hidden && drawn && shape && shape != blank && blank;
  const bool hiddenReady = frame.hidden && !frame.sprite && blank;
  const bool install = spriteReady || hiddenReady;
  return {install, install};
}

// Host-cursor samples are contaminated by the host's own cursor while the
// host owns the pointer. Treat any sample equal to a host-installed handle as
// uninformative; game shapes pass through.
ThumbnailCursorSample thumbnailHostSample(ThumbnailCursorSample sample, HCURSOR blank, HCURSOR blankAlt,
    HCURSOR snapshotShape, HCURSOR snapshotSource, HCURSOR arrow) {
  if (sample.kind != ThumbnailShapeKind::Shape) return sample;
  if (!sample.shape || sample.shape == blank || sample.shape == blankAlt ||
      sample.shape == snapshotShape || sample.shape == snapshotSource || sample.shape == arrow)
    return {ThumbnailShapeKind::Uninformative, nullptr};
  return sample;
}

// Arm snapshot: captured in makeHost BEFORE CreateWindowExW. A visible,
// copyable cursor supplies the shape; hidden/no-handle or copy failure falls
// back to explicit IDC_ARROW. Snapshot supplies a shape, never a Hidden state.
struct ThumbnailArmSnapshot { HCURSOR shape{}; HCURSOR source{}; bool owned{}; };
ThumbnailArmSnapshot thumbnailCaptureArmSnapshot(HCURSOR blank, HCURSOR arrow) {
  ThumbnailArmSnapshot snapshot;
  CURSORINFO info{sizeof(info)};
  if (GetCursorInfo(&info) && info.flags == CURSOR_SHOWING && info.hCursor && info.hCursor != blank) {
    HCURSOR copy = reinterpret_cast<HCURSOR>(CopyIcon(info.hCursor));
    if (copy) { snapshot.shape = copy; snapshot.source = info.hCursor; snapshot.owned = true; return snapshot; }
  }
  snapshot.shape = arrow ? arrow : LoadCursorW(nullptr, MAKEINTRESOURCEW(32512));
  snapshot.source = snapshot.shape;
  snapshot.owned = false;
  return snapshot;
}
void thumbnailDestroyArmSnapshot(ThumbnailArmSnapshot& snapshot) {
  if (snapshot.owned && snapshot.shape) DestroyCursor(snapshot.shape);
  snapshot = {};
}

// Hidden signal (E33): game-thread capture or a clipped cursor. Capture is
// primary (E33 holds capture in gameplay, not in menus); clip is secondary.
bool thumbnailHiddenSignal(bool captureKnown, bool captureHeld, bool clipKnown,
    const RECT& clip, const RECT& fullScreen) {
  if (captureKnown && captureHeld) return true;
  if (clipKnown && !EqualRect(&clip, &fullScreen)) return true;
  return false;
}
class ThumbnailHiddenDetector {
  bool stable_{};
  bool lastRaw_{};
  int consecutive_{};
 public:
  void reset() { stable_ = false; lastRaw_ = false; consecutive_ = 0; }
  bool observe(bool raw) {
    if (consecutive_ > 0 && raw == lastRaw_) { if (consecutive_ < 2) ++consecutive_; }
    else { lastRaw_ = raw; consecutive_ = 1; }
    if (consecutive_ >= 2) stable_ = raw;
    return stable_;
  }
  bool stable() const { return stable_; }
};

// The host thread's cached cursor may already equal the desired handle while
// the displayed cursor is stale (host recreate/Alt-Tab with a still pointer).
// SetCursor(same) returns early, so refresh toggles through another handle.
bool thumbnailHostCursorMatches(bool known, bool showing, HCURSOR global, HCURSOR desired) {
  return known && showing && global && global == desired;
}
struct ThumbnailHostCursorRefresh { bool set; bool toggle; };
ThumbnailHostCursorRefresh thumbnailHostCursorRefresh(HCURSOR cached, HCURSOR desired,
    bool known, bool showing, HCURSOR global) {
  if (!desired) return {false, false};
  if (cached != desired) return {true, false};
  if (thumbnailHostCursorMatches(known, showing, global, desired)) return {false, false};
  return {true, true};
}
// Apply a host cursor without ever passing nullptr to SetCursor. The host
// thread's GetCursor() is only used to detect SetCursor's early return, never
// to read the global (game) cursor.
void thumbnailApplyHostCursor(HCURSOR desired, HCURSOR blank, HCURSOR blankAlt, HCURSOR arrow) {
  if (!desired) return;
  CURSORINFO info{sizeof(info)};
  const bool known = GetCursorInfo(&info) != FALSE;
  const bool showing = known && info.flags == CURSOR_SHOWING;
  const ThumbnailHostCursorRefresh plan =
      thumbnailHostCursorRefresh(GetCursor(), desired, known, showing, info.hCursor);
  if (!plan.set) return;
  if (!plan.toggle) { SetCursor(desired); return; }
  const HCURSOR alternate = desired == blank ? (blankAlt ? blankAlt : arrow)
      : (blank && blank != desired ? blank : arrow);
  if (alternate && alternate != desired) SetCursor(alternate);
  SetCursor(desired);
}
bool thumbnailCursorHandleValid(HCURSOR cursor) {
  if (!cursor) return false;
  ICONINFO info{};
  if (!GetIconInfo(cursor, &info)) return false;
  if (info.hbmColor) DeleteObject(info.hbmColor);
  if (info.hbmMask) DeleteObject(info.hbmMask);
  return true;
}
// Prefer the original captured source handle (system/game cursor) while it is
// still valid; fall back to the owned CopyIcon snapshot copy, then explicit
// IDC_ARROW. Source first avoids selecting an owned copy that would have to
// outlive the snapshot.
HCURSOR thumbnailSnapshotRestoreShape(const ThumbnailArmSnapshot& snapshot, HCURSOR arrow) {
  if (snapshot.source && thumbnailCursorHandleValid(snapshot.source)) return snapshot.source;
  if (snapshot.shape && thumbnailCursorHandleValid(snapshot.shape)) return snapshot.shape;
  return arrow ? arrow : LoadCursorW(nullptr, MAKEINTRESOURCEW(32512));
}
struct ThumbnailCursorRelease {
  bool released{};
  HCURSOR restored{};
};
// Restore the supplied captured shape when the global cursor is one of ours:
// the 1x1 blank, the alternate blank, the owned snapshot copy installed for
// VisibleFallback, or the captured snapshot source. Never overwrite an
// unrelated game-set shape and never call SetCursor(nullptr).
ThumbnailCursorRelease thumbnailReleaseHostCursor(HCURSOR blank, HCURSOR blankAlt,
    HCURSOR restoreShape, HCURSOR arrow, HCURSOR ownedSnapshotShape = nullptr,
    HCURSOR snapshotSource = nullptr) {
  CURSORINFO info{sizeof(info)};
  const bool known = GetCursorInfo(&info) != FALSE && info.flags == CURSOR_SHOWING;
  const HCURSOR current = known ? info.hCursor : nullptr;
  const bool ours = current && (current == blank || current == blankAlt ||
      (ownedSnapshotShape && current == ownedSnapshotShape) ||
      (snapshotSource && current == snapshotSource));
  if (!ours) return {false, nullptr};
  HCURSOR visible = restoreShape;
  if (!visible) visible = arrow ? arrow : LoadCursorW(nullptr, MAKEINTRESOURCEW(32512));
  thumbnailApplyHostCursor(visible, blank, blankAlt, arrow);
  return {true, visible};
}
// Release and then safely retire the arm snapshot. The cursor is restored
// BEFORE the snapshot is freed; a handle still selected by the host thread or
// global cursor is retained rather than destroyed under the pointer.
ThumbnailCursorRelease thumbnailReleaseArmSnapshot(ThumbnailArmSnapshot& snapshot,
    HCURSOR blank, HCURSOR blankAlt, HCURSOR arrow) {
  const HCURSOR restore = thumbnailSnapshotRestoreShape(snapshot, arrow);
  const ThumbnailCursorRelease release = thumbnailReleaseHostCursor(
      blank, blankAlt, restore, arrow, snapshot.shape, snapshot.source);
  const bool ownedSelected = snapshot.owned && snapshot.shape &&
      ((release.released && release.restored == snapshot.shape) ||
       GetCursor() == snapshot.shape);
  if (ownedSelected) snapshot.owned = false; // keep the selected handle alive
  thumbnailDestroyArmSnapshot(snapshot);
  return release;
}

// One displayed frame drives the blank and the sprite in every state. While a
// physical button or a gesture is held the displayed frame and its shape are
// latched; authority keeps observing but cannot change the display until all
// buttons and the gesture are clear.
class ThumbnailCursorDisplay {
  ThumbnailCursorFrame frame_{};
  HCURSOR shape_{};
  bool latched_{};
 public:
  void update(ThumbnailCursorFrame authority, HCURSOR authorityShape, bool hold) {
    if (hold) { latched_ = true; return; }
    latched_ = false;
    ThumbnailCursorFrame next = authority;
    if (next.sprite && next.hidden) next.hidden = false;
    if (next.sprite && authorityShape == nullptr) next = {};
    frame_ = next;
    shape_ = next.sprite ? authorityShape : nullptr;
  }
  void downgrade() { frame_ = {}; shape_ = nullptr; }
  ThumbnailCursorFrame frame() const { return frame_; }
  HCURSOR shape() const { return frame_.sprite ? shape_ : nullptr; }
  bool latched() const { return latched_; }
};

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

// The block's cursor decision. A timed-out question is not evidence and keeps
// the previous frame. TRUE+Shape -> Sprite(shape); TRUE+Hidden -> Hidden;
// TRUE+Uninformative keeps the previous frame (first: Sprite(snapshot) if a
// snapshot shape exists, else Hidden); FALSE+hidden signal -> Hidden; FALSE
// otherwise -> Sprite(snapshot). Hidden is never derived from timeout.
class ThumbnailCursorAuthority {
  bool hasObservation_{};
  ThumbnailCursorAnswer answer_{};
  ThumbnailShapeKind sampleKind_{ThumbnailShapeKind::Uninformative};
  HCURSOR sampleShape_{};
  bool resolved_{};
  ThumbnailCursorFrame frame_{};
  HCURSOR shape_{};
 public:
  void observe(ThumbnailCursorAnswer answer, ThumbnailCursorSample sample) {
    if (!answer.answered) return; // a timed-out question is not evidence
    hasObservation_ = true;
    answer_ = answer;
    sampleKind_ = sample.kind;
    sampleShape_ = sample.kind == ThumbnailShapeKind::Shape ? sample.shape : nullptr;
  }
  ThumbnailCursorFrame frame(HCURSOR snapshotShape, bool hiddenSignal, HCURSOR& shapeOut) {
    if (!hasObservation_) {
      shapeOut = nullptr;
      return frame_; // visible fallback until the first answer
    }
    ThumbnailCursorFrame next = resolved_ ? frame_ : ThumbnailCursorFrame{};
    HCURSOR nextShape = resolved_ ? shape_ : nullptr;
    if (answer_.wantsPointer) {
      if (sampleKind_ == ThumbnailShapeKind::Shape && sampleShape_) {
        next = {true, false}; nextShape = sampleShape_;
      } else if (sampleKind_ == ThumbnailShapeKind::Hidden) {
        next = {false, true}; nextShape = nullptr;
      } else if (!resolved_) {
        if (snapshotShape) { next = {true, false}; nextShape = snapshotShape; }
        else { next = {false, true}; nextShape = nullptr; }
      }
    } else if (hiddenSignal) {
      next = {false, true}; nextShape = nullptr;
    } else {
      next = {true, false}; nextShape = snapshotShape;
    }
    resolved_ = true;
    frame_ = next;
    shape_ = nextShape;
    shapeOut = nextShape;
    return frame_;
  }
  ThumbnailCursorFrame frame() const { return frame_; }
  HCURSOR shape() const { return shape_; }
  void clear() {
    hasObservation_ = false; answer_ = {};
    sampleKind_ = ThumbnailShapeKind::Uninformative; sampleShape_ = nullptr;
    resolved_ = false; frame_ = {}; shape_ = nullptr;
  }
};

// Cache key for the ASR cursor-ask target. Only the HWND asked for
// WM_SETCURSOR is cached; sprite/visual/input coordinates are never cached.
// Recompute when any of these inputs changes or the bounded fallback elapses.
struct ThumbnailCursorAskCache {
  POINT pointer{};
  bool pointerKnown{};
  bool hiddenStable{};
  HWND gestureRecipient{};
  HWND foreground{};
  HWND source{};
  bool warped{};
};
constexpr long long kThumbnailCursorAskFallbackMs = 50;
inline bool thumbnailCursorAskTargetDue(const ThumbnailCursorAskCache& current,
    const ThumbnailCursorAskCache& cached, bool valid, long long elapsedMs) {
  if (!valid) return true;
  if (current.pointerKnown != cached.pointerKnown) return true;
  if (current.pointerKnown &&
      (current.pointer.x != cached.pointer.x || current.pointer.y != cached.pointer.y)) return true;
  if (current.hiddenStable != cached.hiddenStable) return true;
  if (current.gestureRecipient != cached.gestureRecipient) return true;
  if (current.foreground != cached.foreground) return true;
  if (current.source != cached.source) return true;
  if (current.warped != cached.warped) return true;
  return elapsedMs >= kThumbnailCursorAskFallbackMs || elapsedMs < 0;
}

// ASR output eligibility is re-checked at a bounded 1 s interval instead of
// four times a second; display/DPI/settings broadcasts invalidate it at once.
// The check stays fail-closed: a failed or changed query tears the host down.
constexpr unsigned kThumbnailOutputCheckMs = 1000;
inline bool thumbnailOutputRecheckMessage(UINT message) {
  return message == WM_DISPLAYCHANGE || message == WM_DPICHANGED || message == WM_SETTINGCHANGE;
}
// A cached IDXGIFactory1 caches adapters/outputs at creation, so a missing
// factory or a non-current factory (IsCurrent() == FALSE) must be recreated
// before enumerating; a current factory is reused without per-tick churn.
inline bool thumbnailCachedFactoryNeedsRecreate(bool cached, bool isCurrent) {
  return !cached || !isCurrent;
}

// The game question runs on its own thread. The host window procedure must
// never call SendMessageTimeout: WM_SETCURSOR arrives per mouse move on the
// thread that also pumps the LL mouse hook, so a 50 ms stall there is felt as
// input lag. This worker asks with the same bound, samples the shape and
// publishes the whole observation under a monotonic revision; the host applies
// the newest observation on its next tick.
class ThumbnailCursorAsker {
 public:
  struct TargetSnapshot {
    HWND window{};
    LPARAM detail{};
  };
  struct Observation {
    unsigned long long revision{};
    ThumbnailCursorAnswer answer{};
    ThumbnailCursorSample sample{};
    bool rehidden{};
  };
 private:
  static constexpr DWORD kTimeoutMs = 50;
  static constexpr unsigned kPollMs = 200; // five questions a second
  static constexpr unsigned kMinAskIntervalMs = 110; // coalesce >= 100 ms apart
  std::thread thread_;
  std::atomic<bool> stop_{false};
  std::atomic<bool> requested_{false};
  std::atomic<bool> permit_{false};
  std::atomic<unsigned long long> asks_{0};
  std::atomic<unsigned long long> reinstalls_{0};
  mutable std::mutex waitMutex_;
  std::condition_variable waitCv_;
  unsigned long long requestGeneration_{}; // guarded by waitMutex_
  mutable std::mutex targetMutex_;
  HWND target_{nullptr};
  LPARAM detail_{0};
  HCURSOR blank_{};
  HCURSOR blankAlt_{};
  mutable std::mutex mutex_;
  Observation published_{};
  unsigned long long revision_{};
  std::thread::id workerId_{};
  void publish(ThumbnailCursorAnswer answer, ThumbnailCursorSample sample, bool rehidden) {
    std::lock_guard<std::mutex> lock(mutex_);
    published_.revision = ++revision_;
    published_.answer = answer;
    published_.sample = sample;
    published_.rehidden = rehidden;
  }
  ThumbnailCursorSample sampleShape() const {
    CURSORINFO info{sizeof(info)};
    if (!GetCursorInfo(&info)) return {};
    ThumbnailCursorSample sample = thumbnailCursorSample(info.flags, info.hCursor, blank_);
    // Both host blank handles are host-owned, not a game shape.
    if (sample.kind == ThumbnailShapeKind::Shape && blankAlt_ && sample.shape == blankAlt_)
      return {ThumbnailShapeKind::Uninformative, nullptr};
    return sample;
  }
  void run() {
    {
      std::lock_guard<std::mutex> lock(mutex_);
      workerId_ = std::this_thread::get_id();
    }
    auto lastAsk = std::chrono::steady_clock::now() - std::chrono::milliseconds(kMinAskIntervalMs);
    auto due = std::chrono::steady_clock::now();
    for (;;) {
      bool ask = false;
      {
        std::unique_lock<std::mutex> lock(waitMutex_);
        for (;;) {
          if (stop_.load()) return;
          const auto now = std::chrono::steady_clock::now();
          const long long sinceLast =
              std::chrono::duration_cast<std::chrono::milliseconds>(now - lastAsk).count();
          const bool dueReached = now >= due;
          const long long untilDue = dueReached ? 0
              : (std::max)(1LL, std::chrono::duration_cast<std::chrono::milliseconds>(due - now).count());
          const AskPlan plan = planAsk(sinceLast, untilDue, requested_.load());
          if (plan.ask) {
            requested_.store(false);
            ask = true;
            break;
          }
          const auto wakeAt = now + std::chrono::milliseconds(plan.waitMs);
          const unsigned long long seenGeneration = requestGeneration_;
          waitCv_.wait_until(lock, wakeAt, [&] {
            return stop_.load() || requestGeneration_ != seenGeneration;
          });
        }
      }
      if (!ask) continue;
      const auto now = std::chrono::steady_clock::now();
      lastAsk = now;
      due = now + std::chrono::milliseconds(kPollMs);
      ++asks_;
      const TargetSnapshot target = this->target();
      if (!target.window) {
        // Nothing to ask means nothing to draw: the pointer belongs to the
        // game or to the desktop.
        publish({true, false}, {}, false);
      } else {
        const ThumbnailCursorAnswer answer = thumbnailAskCursor(target.window, target.detail, kTimeoutMs);
        if (answer.answered) {
          const ThumbnailCursorSample sample = sampleShape();
          const bool rehidden = rehideAfterAsk(answer, sample, blank_, permit_.load());
          if (rehidden) ++reinstalls_;
          publish(answer, sample, rehidden);
        } else {
          publish(answer, {}, false); // timeout: the host ignores it
        }
      }
    }
  }
 public:
  struct AskPlan {
    bool ask;
    long long waitMs;
  };
  // Pure schedule for the notified worker wait: ask immediately when the
  // 110 ms minimum interval has elapsed and either the 200 ms poll is due or a
  // request is pending; otherwise wait at least 1 ms (never busy-spin).
  static AskPlan planAsk(long long sinceLastAskMs, long long untilDueMs, bool requested) {
    const long long minInterval = static_cast<long long>(kMinAskIntervalMs);
    if (sinceLastAskMs >= minInterval && (untilDueMs <= 0 || requested))
      return {true, 0};
    long long waitMs;
    if (requested) {
      waitMs = minInterval - sinceLastAskMs;
    } else {
      const long long toInterval = (std::max)(0LL, minInterval - sinceLastAskMs);
      waitMs = (std::max)(toInterval, untilDueMs);
    }
    return {false, (std::max)(1LL, waitMs)};
  }
  // Re-install the blank immediately after sampling, before publishing, only
  // for a permitted frame whose answer wants a drawable shape. A non-owner
  // worker thread's SetCursor does not change the global cursor; this rehide
  // is defensive, and the owner-thread host tick re-assert is the mechanism
  // that actually keeps the blank displayed.
  static bool shouldRehide(ThumbnailCursorAnswer answer, ThumbnailCursorSample sample, HCURSOR blank, bool permit) {
    return answer.answered && answer.wantsPointer && permit && blank &&
        sample.kind == ThumbnailShapeKind::Shape && sample.shape && sample.shape != blank;
  }
  static bool rehideAfterAsk(ThumbnailCursorAnswer answer, ThumbnailCursorSample sample, HCURSOR blank, bool permit) {
    if (!shouldRehide(answer, sample, blank, permit)) return false;
    SetCursor(blank);
    return true;
  }
  ThumbnailCursorAsker() = default;
  ThumbnailCursorAsker(const ThumbnailCursorAsker&) = delete;
  ThumbnailCursorAsker& operator=(const ThumbnailCursorAsker&) = delete;
  ~ThumbnailCursorAsker() { stop(); }
  bool start(HCURSOR blank, HCURSOR blankAlt = nullptr) {
    if (thread_.joinable()) return true;
    blank_ = blank;
    blankAlt_ = blankAlt;
    permit_ = false;
    asks_ = 0;
    reinstalls_ = 0;
    {
      std::lock_guard<std::mutex> lock(waitMutex_);
      stop_ = false;
      requested_ = false;
      requestGeneration_ = 0;
    }
    {
      std::lock_guard<std::mutex> lock(targetMutex_);
      target_ = nullptr;
      detail_ = 0;
    }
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
    {
      std::lock_guard<std::mutex> lock(waitMutex_);
      stop_ = true;
    }
    waitCv_.notify_all();
    if (thread_.joinable()) thread_.join();
  }
  bool started() const { return thread_.joinable(); }
  std::thread::id workerId() const {
    std::lock_guard<std::mutex> lock(mutex_);
    return workerId_;
  }
  void setPermit(bool permit) { permit_ = permit; }
  bool permit() const { return permit_.load(); }
  unsigned long long asks() const { return asks_.load(); }
  unsigned long long reinstalls() const { return reinstalls_.load(); }
  void setTarget(HWND window, LPARAM detail) {
    std::lock_guard<std::mutex> lock(targetMutex_);
    target_ = window;
    detail_ = detail;
  }
  TargetSnapshot target() const {
    std::lock_guard<std::mutex> lock(targetMutex_);
    return {target_, detail_};
  }
  void requestAsk() {
    {
      std::lock_guard<std::mutex> lock(waitMutex_);
      requested_ = true;
      ++requestGeneration_;
    }
    waitCv_.notify_one();
  }
  Observation latestObservation() const {
    std::lock_guard<std::mutex> lock(mutex_);
    return published_;
  }
};

class ThumbnailGesture {
  struct Slot {
    MouseEvent held{};
    HWND previousDown{};
    LPARAM pressPoint{};
    bool moved{};
  };
  Slot slots_[std::size(kButtonMessages)]{};
 public:
  HWND recipient() const {
    for (const auto& s : slots_) if (s.held.target) return s.held.target;
    return nullptr;
  }
  bool record(MouseEvent& event, bool wantsDouble) {
    const auto* edge = buttonEdge(event.message, event.wparam);
    const LPARAM eventPoint = event.lparam;
    if (edge) {
      auto& slot = slots_[edge - kButtonMessages];
      if (event.message == edge->up) {
        if (slot.held.target != event.target) return false; // late up after reconciliation
        // A stationary click uses the latched press point for its release too.
        // If a move intervened this is a drag and the release event-time point
        // stays. The dispatcher never re-maps an in-flight down or up.
        if (!slot.moved) event.lparam = slot.pressPoint;
        slot.held = {};
        slot.pressPoint = 0;
        slot.moved = false;
      } else {
        if (event.message == edge->twice && (!wantsDouble || slot.previousDown != event.target))
          event.message = edge->down;
        slot.held = event;
        slot.pressPoint = eventPoint;
        slot.moved = false;
        slot.previousDown = event.target;
      }
    }
    if (edge || event.message == WM_MOUSEMOVE) {
      for (auto& s : slots_) {
        if (s.held.target != event.target) continue;
        if (event.message == WM_MOUSEMOVE) {
          s.held.lparam = event.lparam;
          s.moved = true;
        } else if (!edge || event.message != edge->up) {
          s.held.lparam = eventPoint;
        } else if (event.message == edge->up) {
          s.held.lparam = eventPoint;
        }
      }
    }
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
      slots_[i].pressPoint = 0;
      slots_[i].moved = false;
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
  Microsoft::WRL::ComPtr<IDXGIFactory1> dxgiFactory_;
  std::vector<DISPLAYCONFIG_PATH_INFO> displayPaths_;
  std::vector<DISPLAYCONFIG_MODE_INFO> displayModes_;
  bool outputRecheck_{};
  Clock::time_point nextWarning_{};
  Clock::time_point nextHostAttempt_{};
  bool cleanupRetryPending_{};
  bool invalidRevision_{};
  ThumbnailPointerMap pointer_{};
  ThumbnailGesture gesture_;
  // Routing input and drawing a pointer are independent decisions: this flag is
  // the block's, and ThumbnailCursorFrame below is the game's answer.
  bool routing_{};
  // One displayed frame drives the blank and the sprite in all three modes
  // (Sprite, Hidden, VisibleFallback). The asker permit is true only while a
  // blank is actually installed.
  ThumbnailCursorDisplay display_;
  bool blankPermitted_{};
  HCURSOR blankAlt_{thumbnailBlankCursorAlt()};
  ThumbnailArmSnapshot snapshot_;
  ThumbnailHiddenDetector hiddenDetector_;
  bool hiddenStable_{};
  Clock::time_point nextHiddenSample_{};
  static constexpr unsigned kHiddenPollMs = 50;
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
  LPARAM cursorAskDetail_{MAKELPARAM(HTCLIENT, WM_MOUSEMOVE)};
  bool cursorAskWarped_{};
  ThumbnailCursorAskCache cursorAskCache_{};
  Clock::time_point cursorAskComputedAt_{};
  bool cursorAskCacheValid_{};
  HCURSOR arrow_{LoadCursorW(nullptr, MAKEINTRESOURCEW(32512))};
  HCURSOR blank_{thumbnailBlankCursor()};
  RECT outputBounds_{};
  ThumbnailFill fill_{ThumbnailFill::Stretch};
  ThumbnailFill appliedFill_{ThumbnailFill::Stretch};
  static constexpr wchar_t className_[] = L"ArcPowerThumbnailAsrHostV1";
  // The host answers WM_SETCURSOR from the displayed frame that has actually
  // been drawn and permitted, so a consumed message never leaves the game's
  // last shape (a wait cursor) or the unset host busy ring stuck on screen.
  // It never waits on the game and never asks per message: the asker polls and
  // re-asks only on target/detail/recipient/foreground/mode changes, coalesced
  // with a bounded rate.
  LRESULT setCursor(HWND h, UINT msg, LPARAM detail) {
    if (LOWORD(detail) != HTCLIENT) {
      // Native/release is only for the host not being under the pointer.
      releaseHostCursorForStop();
      return DefWindowProcW(h, msg, reinterpret_cast<WPARAM>(h), detail);
    }
    // No question is asked per WM_SETCURSOR. Re-assert the active mode from the
    // displayed frame; never leave the host thread's unset busy-ring cursor
    // (IDC_WAIT) showing, and never hide the cursor with SetCursor(nullptr).
    if (display_.frame().blank() && blankPermitted_ && blank_) {
      setHostCursor(blank_);
    } else {
      setHostCursor(visibleFallbackShape());
    }
    return TRUE;
  }
  // The window whose handler decides the cursor for this position. While the
  // block owns the pointer the system would ask the child under the hotspot; a
  // hotspot outside the mapped image has no recipient. While the game owns the
  // pointer the hotspot is in the game's own client, so mapping it through the
  // image would query an unrelated child: ask the game's own window instead.
  HWND cursorTarget(bool mapped, const POINT* cursorPosition = nullptr) const {
    if (mapped) {
      POINT hotspot{};
      if (cursorPosition) hotspot = *cursorPosition;
      else if (!GetCursorPos(&hotspot)) return nullptr;
      return cursorRecipient(hotspot);
    }
    if (source_ && GetForegroundWindow() == source_ && windowBelongsToGame(source_, source_, pid_)) return source_;
    return nullptr;
  }
  void requestOutputRecheck() {
    outputRecheck_ = true;
    dxgiFactory_.Reset();
  }
  // Recomputes the asker target only when the cache key changed or the 50 ms
  // fallback elapsed. The caller's already-read GetCursorPos is reused for the
  // warped recipient mapping, so a recompute costs one pointer read, and a
  // stationary tick skips the child/DPI/recipient chain entirely.
  void refreshCursorAskTarget(const Clock::time_point now, bool force) {
    POINT pointer{};
    const bool pointerKnown = GetCursorPos(&pointer) != FALSE;
    ThumbnailCursorAskCache current{};
    current.pointer = pointer;
    current.pointerKnown = pointerKnown;
    current.hiddenStable = hiddenStable_;
    current.gestureRecipient = gesture_.recipient();
    current.foreground = GetForegroundWindow();
    current.source = source_;
    current.warped = warpedPointer_;
    const long long elapsed =
        std::chrono::duration_cast<std::chrono::milliseconds>(now - cursorAskComputedAt_).count();
    if (!force && !thumbnailCursorAskTargetDue(current, cursorAskCache_, cursorAskCacheValid_, elapsed)) return;
    const HWND target = pointerKnown ? cursorTarget(true, &pointer) : nullptr;
    const LPARAM detail = MAKELPARAM(HTCLIENT, WM_MOUSEMOVE);
    const bool changed = target != cursorAskTarget_ || detail != cursorAskDetail_ ||
        warpedPointer_ != cursorAskWarped_ || !appliedObservationRevision_;
    cursorAskTarget_ = target;
    cursorAskDetail_ = detail;
    cursorAskWarped_ = warpedPointer_;
    cursorAskCache_ = current;
    cursorAskCacheValid_ = true;
    cursorAskComputedAt_ = now;
    if (changed && cursorAsker_.started()) {
      cursorAsker_.setTarget(target, detail);
      cursorAsker_.requestAsk();
    }
  }
  HCURSOR visibleFallbackShape() const { return snapshot_.shape ? snapshot_.shape : arrow_; }
  ThumbnailCursorSample filterHostSample(ThumbnailCursorSample sample) const {
    return thumbnailHostSample(sample, blank_, blankAlt_, snapshot_.shape, snapshot_.source, arrow_);
  }
  void setHostCursor(HCURSOR desired) {
    thumbnailApplyHostCursor(desired, blank_, blankAlt_, arrow_);
  }
  ThumbnailCursorRelease releaseHostCursorForStop() {
    const HCURSOR restore = thumbnailSnapshotRestoreShape(snapshot_, arrow_);
    return thumbnailReleaseHostCursor(blank_, blankAlt_, restore, arrow_, snapshot_.shape, snapshot_.source);
  }
  bool hiddenSignalRaw() const {
    if (!source_) return false;
    bool captureKnown = false, captureHeld = false;
    const DWORD thread = GetWindowThreadProcessId(source_, nullptr);
    if (thread) {
      GUITHREADINFO info{sizeof(info)};
      if (GetGUIThreadInfo(thread, &info)) {
        captureKnown = true;
        captureHeld = info.hwndCapture == source_;
      }
    }
    RECT clip{};
    const bool clipKnown = GetClipCursor(&clip) != FALSE;
    const int vx = GetSystemMetrics(SM_XVIRTUALSCREEN), vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
    const RECT fullScreen{vx, vy, vx + GetSystemMetrics(SM_CXVIRTUALSCREEN),
                          vy + GetSystemMetrics(SM_CYVIRTUALSCREEN)};
    return thumbnailHiddenSignal(captureKnown, captureHeld, clipKnown, clip, fullScreen);
  }  static LRESULT CALLBACK windowProc(HWND h, UINT m, WPARAM w, LPARAM l) {
    if (m == WM_NCCREATE) SetWindowLongPtrW(h, GWLP_USERDATA,
        reinterpret_cast<LONG_PTR>(reinterpret_cast<CREATESTRUCTW*>(l)->lpCreateParams));
    auto* self = reinterpret_cast<ThumbnailAsrRuntime*>(GetWindowLongPtrW(h, GWLP_USERDATA));
    // The host services the enlarged pointer sprite's redraw with its own pump.
    if (cursorTransformRedraw(m)) return 0;
    if (self && thumbnailOutputRecheckMessage(m)) self->requestOutputRecheck();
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
  bool mappedEvent(POINT hotspot, UINT msg, WPARAM keys, MouseEvent& event,
      const POINT* warpedCursor = nullptr) const {
    if (!(source_ == GetForegroundWindow() && windowBelongsToGame(source_, source_, pid_))) return false;
    const auto read = [this](RECT& r) { return clientBounds(source_, r); };
    const auto resolve = [this](POINT c, POINT& p, bool wheel) { return resolveRecipient(c, p, wheel); };
    if (warpedPointer_) {
      // Same source of truth as the SCALE path: the physical pointer inside the
      // game's client, never the host's post-warp lParam. A caller that already
      // read GetCursorPos passes it in instead of taking a second read.
      POINT cursor{};
      if (warpedCursor) cursor = *warpedCursor;
      else if (!GetCursorPos(&cursor)) return false;
      if (!ScreenToClient(source_, &cursor)) return false;
      return thumbnailMouseEventAtClient(pointer_, cursor, source_, pid_, msg, keys, read, resolve, event);
    }
    return thumbnailMouseEvent(pointer_, hotspot, gesture_.recipient() != nullptr, source_, pid_, msg, keys,
        read, resolve, event);
  }
  HWND cursorRecipient(const POINT& hotspot) const {
    MouseEvent mapped{};
    return mappedEvent(hotspot, WM_SETCURSOR, 0, mapped, &hotspot) ? mapped.target : nullptr;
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
    // The asker polls every 200 ms and asks again only when the target,
    // detail, recipient, foreground or pointer mode changes; the worker waits
    // on a notification until its next due/eligible time and coalesces
    // requests with a bounded rate. This thread caches the ask target
    // (recomputing on pointer/state change or the 50 ms fallback), publishes
    // the current target snapshot and applies the newest observation.
    if (cursorAsker_.started()) {
      refreshCursorAskTarget(Clock::now(), false);
      const ThumbnailCursorAsker::Observation observation = cursorAsker_.latestObservation();
      if (observation.revision && observation.revision != appliedObservationRevision_) {
        appliedObservationRevision_ = observation.revision;
        cursor_.observe(observation.answer, filterHostSample(observation.sample));
      }
    }
    // Poll the hidden signal at most every 50 ms; two consecutive polls are
    // required before the state changes (E33 gameplay capture/clip vs menu).
    const auto now = Clock::now();
    if (now >= nextHiddenSample_) {
      nextHiddenSample_ = now + std::chrono::milliseconds(kHiddenPollMs);
      const bool before = hiddenStable_;
      hiddenStable_ = hiddenDetector_.observe(hiddenSignalRaw());
      if (hiddenStable_ != before && cursorAsker_.started()) cursorAsker_.requestAsk();
    }
    // Routing is the block's decision and the cursor frame is the game's. Being
    // here means the host exists over an eligible foreground window, so this is
    // the one state that must never carry the hit-test bit, whatever the game
    // answered about drawing a pointer.
    if (!routeInput(ThumbnailInputState::Active)) return false;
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
    // Latch the currently displayed frame and shape while any physical button
    // or gesture is held; authority keeps observing but cannot change the
    // display until release, when the newest authority frame is applied in
    // this tick. The host installs the blank only after the sprite is drawn.
    const bool hold = pressed != 0 || gesture_.recipient() != nullptr;
    HCURSOR authorityShape{};
    const ThumbnailCursorFrame authorityFrame = cursor_.frame(snapshot_.shape, hiddenStable_, authorityShape);
    display_.update(authorityFrame, authorityShape, hold);
    if (!display_.frame().blank()) {
      blankPermitted_ = false;
      cursorAsker_.setPermit(false);
    }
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
    cursorAsker_.setPermit(false);
    blankPermitted_ = false;
    // Stop asking before the target state is torn down; the worker may be in a
    // bounded SendMessageTimeout, so this waits at most that timeout.
    cursorAsker_.stop();
    appliedObservationRevision_ = 0;
    cursorAskTarget_ = nullptr;
    cursorAskDetail_ = MAKELPARAM(HTCLIENT, WM_MOUSEMOVE);
    cursorAskWarped_ = false;
    cursorAskCache_ = {};
    cursorAskComputedAt_ = {};
    cursorAskCacheValid_ = false;
    outputRecheck_ = false;
    // Drop the cached DXGI factory with the host so topology/rotation/resolution
    // or adapter changes while the host is absent get a fresh enumeration.
    dxgiFactory_.Reset();
    // Restore the captured cursor (source, then owned snapshot, then explicit
    // arrow) BEFORE freeing snapshot handles; never overwrite a game-set
    // unrelated shape and never call SetCursor(nullptr).
    thumbnailReleaseArmSnapshot(snapshot_, blank_, blankAlt_, arrow_);
    cursor_.clear(); warpedPointer_ = false; display_ = {};
    hiddenDetector_.reset(); hiddenStable_ = false; nextHiddenSample_ = {};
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
    dxgiFactory_.Reset();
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
    const bool isCurrent = dxgiFactory_ && dxgiFactory_->IsCurrent() != FALSE;
    if (thumbnailCachedFactoryNeedsRecreate(dxgiFactory_ != nullptr, isCurrent)) {
      dxgiFactory_.Reset();
      if (FAILED(CreateDXGIFactory1(IID_PPV_ARGS(&dxgiFactory_)))) return false;
    }
    IDXGIFactory1* f = dxgiFactory_.Get();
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
    if(displayPaths_.size()<pc) displayPaths_.resize(pc);
    if(displayModes_.size()<mc) displayModes_.resize(mc);
    if(QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS,&pc,displayPaths_.data(),&mc,displayModes_.data(),nullptr)!=ERROR_SUCCESS) return false;
    for(UINT32 i=0;i<pc;i++) {
      auto& t=displayPaths_[i].targetInfo;
      if(t.adapterId.HighPart!=ad.AdapterLuid.HighPart || t.adapterId.LowPart!=ad.AdapterLuid.LowPart) continue;
      DISPLAYCONFIG_SOURCE_DEVICE_NAME n{}; n.header.type=DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME; n.header.size=sizeof(n); n.header.adapterId=displayPaths_[i].sourceInfo.adapterId; n.header.id=displayPaths_[i].sourceInfo.id;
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
    // Arm snapshot BEFORE the host window exists: GetCursorInfo sees the
    // game/desktop cursor, not a host cursor. Visible+copyable supplies the
    // shape; hidden/no-handle/copy failure falls back to explicit IDC_ARROW.
    thumbnailDestroyArmSnapshot(snapshot_);
    snapshot_ = thumbnailCaptureArmSnapshot(blank_, arrow_);
    cursor_.clear(); display_ = {};
    hiddenDetector_.reset(); hiddenStable_ = false; nextHiddenSample_ = Clock::now();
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
    // Guarantee no host busy-ring (IDC_WAIT) before the first decision.
    setHostCursor(visibleFallbackShape());
    HRESULT hr=DwmRegisterThumbnail(host_,source,&thumbnail_); if(FAILED(hr)||!thumbnail_) return false;
    SIZE sz{}; if(FAILED(DwmQueryThumbnailSourceSize(thumbnail_,&sz)) || sz.cx<=0 || sz.cy<=0) return false;
    // One geometry: DWM's destination, the host's input region, the message map
    // and the sprite all come from the same fill of the same rectangles.
    pointer_ = ThumbnailPointerMap::fill(fill_, mi.rcMonitor, client);
    appliedFill_ = fill_;
    // The game question runs on a worker from the first frame; the host thread
    // never blocks on it. Ask immediately instead of waiting for the first poll.
    cursorAsker_.start(blank_, blankAlt_);
    cursorAsker_.setPermit(false);
    cursorAskCache_ = {};
    cursorAskComputedAt_ = {};
    cursorAskCacheValid_ = false;
    cursorAskTarget_ = nullptr;
    cursorAskDetail_ = MAKELPARAM(HTCLIENT, WM_MOUSEMOVE);
    cursorAskWarped_ = false;
    refreshCursorAskTarget(Clock::now(), true);
    outputBounds_ = mi.rcMonitor;
    RECT destination = pointer_.image;
    OffsetRect(&destination, -mi.rcMonitor.left, -mi.rcMonitor.top);
    RECT region = pointer_.asrHostRegion(client);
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
  // the block's state and never reads this. Both read the single displayed
  // frame and its latched shape so blank and sprite always agree.
  bool sprite() const { return display_.frame().sprite; }
  HCURSOR gameCursor() const { return display_.shape(); }
  void setWarpedPointer(bool warped) { warpedPointer_ = warped; }
  // Apply the displayed host cursor after the sprite has been drawn. Sprite
  // installs the blank only after a successful draw; Hidden installs only the
  // blank; VisibleFallback shows the snapshot/explicit arrow (never nullptr).
  // Called every tick, so the correct cursor is re-asserted each tick.
  void applyDrawnCursor() {
    const ThumbnailHostCommit commit = thumbnailHostCommit(display_.frame(), display_.shape(), blank_, true);
    if (commit.installBlank && blank_) {
      setHostCursor(blank_);
      blankPermitted_ = commit.permit;
      cursorAsker_.setPermit(commit.permit);
      return;
    }
    blankPermitted_ = false;
    cursorAsker_.setPermit(false);
    setHostCursor(visibleFallbackShape());
  }
  // Sprite conversion/draw failures are non-fatal after routing is armed: show
  // the visible fallback (no sprite, no blank, snapshot/explicit arrow), keep
  // warp/routing, and log at a bounded rate. Never reset the block or stop the
  // transform for a draw error.
  void spriteDrawFailed() {
    display_.downgrade();
    blankPermitted_ = false;
    cursorAsker_.setPermit(false);
    setHostCursor(visibleFallbackShape());
    warn("scaled cursor sprite could not be drawn; keeping input routing without the enlarged cursor");
  }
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
      outputRecheck_=false;
      nextOutputCheck_=Clock::now()+std::chrono::milliseconds(kThumbnailOutputCheckMs);
    } else {
      const auto outputNow=Clock::now();
      if(outputRecheck_ || outputNow>=nextOutputCheck_) {
        outputRecheck_=false;
        nextOutputCheck_=outputNow+std::chrono::milliseconds(kThumbnailOutputCheckMs);
        if(!outputEligible()) { clearTarget(); nextHostAttempt_=Clock::now()+std::chrono::milliseconds(500); warn("ASR output eligibility changed"); return false; }
      }
    }
    if(GetForegroundWindow()!=source || !IsWindowVisible(host_) || IsIconic(host_)) { clearTarget(); return false; }
    if (!syncPointerMode()) { clearTarget(); warn("ASR pointer setup failed"); return false; }
    return true;
  }
};
