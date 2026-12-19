#include <windows.h>
#include <windowsx.h>
#include <d3d11.h>
#include <dxgi1_3.h>
#include <dxgi1_4.h>
#include <dcomp.h>
#include <dwmapi.h>
#include <d3dcompiler.h>
#include <winrt/base.h>
#include "ArcPower.WindowCapture.h"
#include <wrl/client.h>
#include <atomic>
#include <algorithm>
#include <bit>
#include <climits>
#include <chrono>
#include <cstdio>
#include <iterator>
#include <iostream>
#include <mutex>
#include <condition_variable>
#include <deque>
#include <sstream>
#include <stdexcept>
#include <string>
#include <string_view>
#include <thread>
#include <unordered_map>
#include <utility>
#include <vector>

using Microsoft::WRL::ComPtr;
using namespace winrt;

namespace {

constexpr wchar_t kOverlayClass[] = L"ArcPowerScreenSharpenOverlayV1";
constexpr char kShader[] = R"(
Texture2D image : register(t0); SamplerState samp : register(s0);
cbuffer Params : register(b0) { float2 invSize; float amount; float pad; };
struct VOut { float4 pos : SV_Position; float2 uv : TEXCOORD0; };
VOut VS(uint id : SV_VertexID) {
  VOut o; float2 p=float2((id<<1)&2,id&2); o.uv=p;
  o.pos=float4(p*float2(2,-2)+float2(-1,1),0,1); return o;
}
float4 PS(VOut i) : SV_Target {
  float4 c=image.Sample(samp,i.uv);
  if(amount<=0.0) return c;
  float3 n=image.Sample(samp,i.uv+float2(0,-invSize.y)).rgb;
  float3 s=image.Sample(samp,i.uv+float2(0, invSize.y)).rgb;
  float3 e=image.Sample(samp,i.uv+float2(invSize.x,0)).rgb;
  float3 w=image.Sample(samp,i.uv+float2(-invSize.x,0)).rgb;
  float3 detail=clamp(c.rgb-(n+s+e+w)*0.25,-0.20,0.20);
  c.rgb=saturate(c.rgb+amount*detail); return c;
})";

constexpr char kLanczosShader[] = R"(
Texture2D image : register(t0); SamplerState samp : register(s0);
cbuffer Params : register(b0) { float2 sourceSize; float2 destinationSize; uint axis; uint3 padding; };
struct VOut { float4 pos : SV_Position; float2 uv : TEXCOORD0; };
VOut VS(uint id : SV_VertexID) {
  VOut o; float2 p=float2((id<<1)&2,id&2); o.uv=p;
  o.pos=float4(p*float2(2,-2)+float2(-1,1),0,1); return o;
}
float sinc(float x) { if (abs(x) < 0.00001) return 1.0; x *= 3.14159265359; return sin(x) / x; }
float lanczos(float x) { x = abs(x); return x < 3.0 ? sinc(x) * sinc(x / 3.0) : 0.0; }
float4 ResizePS(VOut i) : SV_Target {
  float sourceLength = axis == 0 ? sourceSize.x : sourceSize.y;
  float destinationLength = axis == 0 ? destinationSize.x : destinationSize.y;
  float coordinate = (axis == 0 ? i.uv.x : i.uv.y) * sourceLength - 0.5;
  float scale = sourceLength / destinationLength;
  float support = max(1.0, scale) * 3.0;
  int first = (int)ceil(coordinate - support);
  int last = (int)floor(coordinate + support);
  float4 total = 0.0; float weightTotal = 0.0;
  [loop] for (int sampleIndex = first; sampleIndex <= last; ++sampleIndex) {
    float distance = (sampleIndex - coordinate) / max(1.0, scale);
    float weight = lanczos(distance);
    float2 uv = i.uv;
    if (axis == 0) uv.x = (sampleIndex + 0.5) / sourceSize.x;
    else uv.y = (sampleIndex + 0.5) / sourceSize.y;
    total += image.Sample(samp, uv) * weight;
    weightTotal += weight;
  }
  return weightTotal > 0.00001 ? total / weightTotal : image.Sample(samp, i.uv);
})";

struct Command { DWORD pid{}; int percent{}; bool asr{}; bool scale{}; unsigned long long revision{}; unsigned long long expectedCreation{}; };
std::mutex g_commandMutex;
Command g_command;
std::atomic<bool> g_stop{false};
std::mutex g_outputMutex;
// Captured before wmain so the +Nms timestamp on the first status line is
// monotonic time since process start, not since the first status call.
const long long g_logStartQpc = [] { LARGE_INTEGER value{}; QueryPerformanceCounter(&value); return value.QuadPart; }();
// Diagnostic timestamp prefix, enabled only by the explicit --log-timestamps
// CLI flag. It is deliberately not selectable from the environment: a managed
// app launch inherits the app's environment, and both protocol consumers anchor
// on unprefixed READY/ACTIVE/IDLE records, so an inherited variable must never
// be able to prefix them.
bool g_logTimestampsEnabled = false;
void warning(const std::string& text);

struct MouseForwardState {
  HWND game{};
  HWND inputTarget{};
  RECT viewport{};
  UINT sourceWidth{};
  UINT sourceHeight{};
  unsigned buttons{};
  DWORD gamePid{};
};
MouseForwardState g_mouse;
enum MouseButton : unsigned { kLeft = 1, kRight = 2, kMiddle = 4, kX1 = 8, kX2 = 16 };

struct ButtonMessages { unsigned bit; UINT down, twice, up, key, vk, xbutton; };
constexpr ButtonMessages kButtonMessages[] = {
  {kLeft, WM_LBUTTONDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONUP, MK_LBUTTON, VK_LBUTTON, 0},
  {kRight, WM_RBUTTONDOWN, WM_RBUTTONDBLCLK, WM_RBUTTONUP, MK_RBUTTON, VK_RBUTTON, 0},
  {kMiddle, WM_MBUTTONDOWN, WM_MBUTTONDBLCLK, WM_MBUTTONUP, MK_MBUTTON, VK_MBUTTON, 0},
  {kX1, WM_XBUTTONDOWN, WM_XBUTTONDBLCLK, WM_XBUTTONUP, MK_XBUTTON1, VK_XBUTTON1, XBUTTON1},
  {kX2, WM_XBUTTONDOWN, WM_XBUTTONDBLCLK, WM_XBUTTONUP, MK_XBUTTON2, VK_XBUTTON2, XBUTTON2},
};
const ButtonMessages* buttonEdge(UINT msg, WPARAM keys) {
  for (const auto& b : kButtonMessages)
    if ((msg == b.down || msg == b.twice || msg == b.up) && (!b.xbutton || b.xbutton == GET_XBUTTON_WPARAM(keys))) return &b;
  return nullptr;
}

struct MouseEvent {
  HWND target{}; UINT message{}; WPARAM wparam{}; LPARAM lparam{}; bool releaseAll{};
  HWND gameRoot{}; DWORD processId{};
  bool foregroundOnly{};
};
struct HeldButtonsState { HWND gameRoot{}; DWORD processId{}; unsigned buttons{}; LPARAM lastClientPoint{}; };
constexpr size_t kMaxQueuedMouseMoves = 8;

void enqueueBoundedMouseMove(std::deque<MouseEvent>& events, MouseEvent event, size_t maxMoves,
    size_t& droppedMoves, size_t& coalescedMoves) {
  if (event.message == WM_MOUSEMOVE && !event.releaseAll) {
    if (!events.empty()) {
      auto& last = events.back();
      if (last.message == WM_MOUSEMOVE && !last.releaseAll && last.target == event.target && last.wparam == event.wparam) {
        last = event;
        ++coalescedMoves;
        return;
      }
    }
    maxMoves = (std::max)(size_t{1}, maxMoves);
    const size_t pendingMoves = static_cast<size_t>(std::count_if(events.begin(), events.end(), [](const MouseEvent& queued) {
      return queued.message == WM_MOUSEMOVE && !queued.releaseAll;
    }));
    if (pendingMoves >= maxMoves) {
      const auto oldestMove = std::find_if(events.begin(), events.end(), [](const MouseEvent& queued) {
        return queued.message == WM_MOUSEMOVE && !queued.releaseAll;
      });
      if (oldestMove != events.end()) { events.erase(oldestMove); ++droppedMoves; }
    }
  }
  events.push_back(event);
}

void eraseQueuedGameEvents(std::deque<MouseEvent>& events, HWND gameRoot, DWORD processId) {
  events.erase(std::remove_if(events.begin(), events.end(), [&](const MouseEvent& event) {
    return !event.releaseAll && event.gameRoot == gameRoot && event.processId == processId;
  }), events.end());
}

std::vector<HWND> heldTargetsForGame(const std::unordered_map<HWND, HeldButtonsState>& held,
    HWND gameRoot, DWORD processId) {
  std::vector<HWND> targets;
  for (const auto& [target, state] : held)
    if (state.buttons && state.gameRoot == gameRoot && state.processId == processId) targets.push_back(target);
  return targets;
}

LPARAM heldClientPointForTarget(const std::unordered_map<HWND, HeldButtonsState>& held, HWND target,
    HWND gameRoot, DWORD processId) {
  const auto found = held.find(target);
  if (found == held.end() || found->second.gameRoot != gameRoot || found->second.processId != processId) return 0;
  return found->second.lastClientPoint;
}

bool windowIdentityMatches(bool isWindow, DWORD actualPid, HWND actualRoot, HWND expectedRoot, DWORD expectedPid) {
  return isWindow && expectedRoot && expectedPid && actualRoot == expectedRoot && actualPid == expectedPid;
}

bool windowBelongsToGame(HWND target, HWND gameRoot, DWORD processId) {
  if (!target || !gameRoot || !processId || !IsWindow(target)) return false;
  DWORD actualPid{}; GetWindowThreadProcessId(target, &actualPid);
  HWND actualRoot = GetAncestor(target, GA_ROOT);
  return windowIdentityMatches(true, actualPid, actualRoot, gameRoot, processId);
}

using SteadyTime = std::chrono::steady_clock::time_point;
SteadyTime selectCleanupDeadline(SteadyTime normalDeadline, bool shutdownStarted, SteadyTime sharedShutdownDeadline) {
  return shutdownStarted ? sharedShutdownDeadline : normalDeadline;
}

bool releaseAlreadyScheduled(const std::deque<MouseEvent>& events, bool activeRelease,
    HWND activeRoot, DWORD activePid, HWND requestedRoot, DWORD requestedPid) {
  if (activeRelease && activeRoot == requestedRoot && activePid == requestedPid) return true;
  return std::any_of(events.begin(), events.end(), [&](const MouseEvent& event) {
    return event.releaseAll && event.gameRoot == requestedRoot && event.processId == requestedPid;
  });
}

void forgetGameWithoutHeldButtons(std::vector<std::pair<HWND, DWORD>>& games,
    const std::unordered_map<HWND, HeldButtonsState>& held, HWND gameRoot, DWORD processId) {
  const bool stillHeld = std::any_of(held.begin(), held.end(), [&](const auto& entry) {
    return entry.second.buttons && entry.second.gameRoot == gameRoot && entry.second.processId == processId;
  });
  if (stillHeld) return;
  games.erase(std::remove(games.begin(), games.end(), std::make_pair(gameRoot, processId)), games.end());
}

class MouseDispatcher {
 public:
  MouseDispatcher() : worker_([this] { dispatch(); }) {}
  ~MouseDispatcher() { stop(); }
  void enqueue(MouseEvent event) {
    std::lock_guard<std::mutex> lock(mutex_);
    if (stopping_) return;
    pruneInvalidHeldTargetsLocked();
    if (!windowBelongsToGame(event.target, event.gameRoot, event.processId)) {
      if (!invalidIdentityWarned_) {
        invalidIdentityWarned_ = true;
        warning("rejected forwarded mouse event without a valid bound game HWND/PID identity");
      }
      return;
    }
    rememberGameLocked(event.gameRoot, event.processId);
    size_t dropped{};
    enqueueBoundedMouseMove(events_, event, kMaxQueuedMouseMoves, dropped, coalescedMoves_);
    if (dropped) {
      droppedMoves_ += dropped;
      if (!moveOverflowReported_) {
        moveOverflowReported_ = true;
        warning("mouse forwarding queue discarded stale WM_MOUSEMOVE samples to preserve responsiveness");
      }
    }
    ready_.notify_one();
  }
  void clearAndRelease(HWND gameRoot, DWORD processId) {
    std::lock_guard<std::mutex> lock(mutex_);
    if (!stopping_ && windowBelongsToGame(gameRoot, gameRoot, processId)) {
      rememberGameLocked(gameRoot, processId);
      eraseQueuedGameEvents(events_, gameRoot, processId);
      // The single dispatcher can currently be inside a synchronous send.
      // This root sentinel runs after it returns and then reads the updated
      // per-child held-button map, covering a down that was in flight here.
      events_.push_back({gameRoot, 0, 0, 0, true, gameRoot, processId});
      ready_.notify_one();
    }
  }
  void stop() {
    {
      std::lock_guard<std::mutex> lock(mutex_);
      if (!stopping_) {
        shutdownDeadline_ = std::chrono::steady_clock::now() + std::chrono::milliseconds(500);
        shutdownDeadlineSet_ = true;
        events_.erase(std::remove_if(events_.begin(), events_.end(), [](const MouseEvent& event) { return !event.releaseAll; }), events_.end());
        for (const auto& [gameRoot, processId] : knownGames_) {
          const bool alreadyQueued = releaseAlreadyScheduled(events_, activeRelease_, activeReleaseRoot_, activeReleasePid_, gameRoot, processId);
          if (!alreadyQueued) events_.push_back({gameRoot, 0, 0, 0, true, gameRoot, processId});
        }
      }
      std::deque<MouseEvent> releases;
      for (auto it = events_.rbegin(); it != events_.rend(); ++it) {
        const bool alreadyQueued = std::any_of(releases.begin(), releases.end(), [&](const MouseEvent& candidate) {
          return candidate.gameRoot == it->gameRoot && candidate.processId == it->processId;
        });
        if (!alreadyQueued) releases.push_front(*it);
      }
      events_.swap(releases);
      stopping_ = true; ready_.notify_one();
    }
    if (worker_.joinable()) worker_.join();
  }
 private:
  void dispatch() {
    for (;;) {
      MouseEvent event;
      {
        std::unique_lock<std::mutex> lock(mutex_);
        ready_.wait(lock, [&] { return stopping_ || !events_.empty(); });
        if (events_.empty() && stopping_) return;
        event = events_.front(); events_.pop_front();
        if (event.releaseAll) {
          activeRelease_ = true; activeReleaseRoot_ = event.gameRoot; activeReleasePid_ = event.processId;
        }
      }
      if (event.releaseAll) {
        releaseGameTree(event.gameRoot, event.processId);
        {
          std::lock_guard<std::mutex> lock(mutex_);
          activeRelease_ = false; activeReleaseRoot_ = nullptr; activeReleasePid_ = 0;
        }
        continue;
      }
      if (!windowBelongsToGame(event.target, event.gameRoot, event.processId)
          || (event.foregroundOnly && GetForegroundWindow() != event.gameRoot)) continue;
      DWORD_PTR ignored{};
      const bool delivered = SendMessageTimeoutW(event.target, event.message, event.wparam, event.lparam,
          SMTO_ABORTIFHUNG | SMTO_BLOCK, 50, &ignored) != FALSE;
      const auto* edge = buttonEdge(event.message, event.wparam);
      const unsigned button = edge ? edge->bit : 0;
      const bool isDown = edge && event.message != edge->up;
      if (button || event.message == WM_MOUSEMOVE) {
        std::lock_guard<std::mutex> lock(mutex_);
        if (isDown) {
          auto& held = heldButtons_[event.target];
          held.gameRoot = event.gameRoot; held.processId = event.processId;
          held.buttons |= button;
          held.lastClientPoint = event.lparam;
        } else {
          const auto found = heldButtons_.find(event.target);
          if (found != heldButtons_.end() && found->second.gameRoot == event.gameRoot && found->second.processId == event.processId) {
            // WM_MOUSEMOVE/button lParams are client coordinates for this exact
            // recipient HWND; never replace this with wheel screen coordinates.
            found->second.lastClientPoint = event.lparam;
            if (button && delivered) {
              found->second.buttons &= ~button;
              if (!found->second.buttons) heldButtons_.erase(found);
            }
          }
        }
      }
      if (!delivered && GetLastError() == ERROR_ACCESS_DENIED) warning("game rejected forwarded mouse input; input compatibility is not guaranteed");
    }
  }
  void rememberGameLocked(HWND gameRoot, DWORD processId) {
    const auto found = std::find_if(knownGames_.begin(), knownGames_.end(), [&](const auto& identity) {
      return identity.first == gameRoot && identity.second == processId;
    });
    if (found == knownGames_.end()) knownGames_.emplace_back(gameRoot, processId);
  }
  void pruneInvalidHeldTargetsLocked() {
    for (auto it = heldButtons_.begin(); it != heldButtons_.end();) {
      if (!windowBelongsToGame(it->first, it->second.gameRoot, it->second.processId))
        it = heldButtons_.erase(it);
      else ++it;
    }
  }
  void releaseGameTree(HWND gameRoot, DWORD processId) {
    const auto normalDeadline = std::chrono::steady_clock::now() + std::chrono::milliseconds(500);
    const auto cleanupDeadline = [&] {
      std::lock_guard<std::mutex> lock(mutex_);
      return selectCleanupDeadline(normalDeadline, shutdownDeadlineSet_, shutdownDeadline_);
    };
    auto targets = [&] {
      std::lock_guard<std::mutex> lock(mutex_);
      return heldTargetsForGame(heldButtons_, gameRoot, processId);
    }();
    for (HWND target : targets) {
      if (std::chrono::steady_clock::now() >= cleanupDeadline()) break;
      unsigned held{};
      LPARAM point{};
      {
        std::lock_guard<std::mutex> lock(mutex_);
        const auto found = heldButtons_.find(target);
        if (found == heldButtons_.end() || found->second.gameRoot != gameRoot || found->second.processId != processId) continue;
        held = found->second.buttons;
        point = heldClientPointForTarget(heldButtons_, target, gameRoot, processId);
      }
      if (!held) continue;
      if (!windowBelongsToGame(target, gameRoot, processId)) {
        std::lock_guard<std::mutex> lock(mutex_); heldButtons_.erase(target); continue;
      }
      // Cleanup gets a short bounded synchronous attempt and then a queued
      // release fallback. This avoids holding overlay teardown on a hung game.
      auto releaseWithinDeadline = [&](UINT message, WPARAM keys, unsigned button) {
        const auto currentDeadline = cleanupDeadline();
        const auto remaining = std::chrono::duration_cast<std::chrono::milliseconds>(currentDeadline - std::chrono::steady_clock::now()).count();
        if (remaining <= 0) return;
        const UINT timeout = static_cast<UINT>((std::min)(20LL, remaining));
        releaseButton(target, gameRoot, processId, held, message, keys, point, button, timeout, true);
      };
      releaseWithinDeadline(WM_LBUTTONUP, 0, kLeft);
      releaseWithinDeadline(WM_RBUTTONUP, 0, kRight);
      releaseWithinDeadline(WM_MBUTTONUP, 0, kMiddle);
      releaseWithinDeadline(WM_XBUTTONUP, MAKEWPARAM(0, XBUTTON1), kX1);
      releaseWithinDeadline(WM_XBUTTONUP, MAKEWPARAM(0, XBUTTON2), kX2);
      if (std::chrono::steady_clock::now() >= cleanupDeadline()) break;
    }
    {
      std::lock_guard<std::mutex> lock(mutex_);
      const bool stillHeld = std::any_of(heldButtons_.begin(), heldButtons_.end(), [&](const auto& entry) {
        return entry.second.buttons && entry.second.gameRoot == gameRoot && entry.second.processId == processId;
      });
      if (stillHeld) warning("one or more mouse-button releases remain pending after bounded game-window cleanup");
      forgetGameWithoutHeldButtons(knownGames_, heldButtons_, gameRoot, processId);
    }
  }
  void releaseButton(HWND target, HWND gameRoot, DWORD processId, unsigned held, UINT message, WPARAM keys, LPARAM point,
      unsigned button, UINT timeoutMs = 50, bool postOnTimeout = false) {
    if (!(held & button) || !windowBelongsToGame(target, gameRoot, processId)) return;
    DWORD_PTR ignored{};
    bool accepted = SendMessageTimeoutW(target, message, keys, point, SMTO_ABORTIFHUNG | SMTO_BLOCK, timeoutMs, &ignored) != FALSE;
    if (!accepted && postOnTimeout && windowBelongsToGame(target, gameRoot, processId))
      accepted = PostMessageW(target, message, keys, point) != FALSE;
    if (accepted) {
      std::lock_guard<std::mutex> lock(mutex_);
      const auto found = heldButtons_.find(target);
      if (found != heldButtons_.end() && found->second.gameRoot == gameRoot && found->second.processId == processId) {
        found->second.buttons &= ~button;
        if (!found->second.buttons) heldButtons_.erase(found);
      }
    }
  }
  std::mutex mutex_;
  std::condition_variable ready_;
  std::deque<MouseEvent> events_;
  std::unordered_map<HWND, HeldButtonsState> heldButtons_;
  std::vector<std::pair<HWND, DWORD>> knownGames_;
  SteadyTime shutdownDeadline_{};
  HWND activeReleaseRoot_{};
  DWORD activeReleasePid_{};
  size_t droppedMoves_{};
  size_t coalescedMoves_{};
  bool shutdownDeadlineSet_{};
  bool activeRelease_{};
  bool invalidIdentityWarned_{};
  bool moveOverflowReported_{};
  bool stopping_{};
  std::thread worker_;
};
MouseDispatcher g_mouseDispatcher;
#include "ArcPower.CursorTransform.h"

LONG mapInputAxis(LONG coordinate, UINT sourceExtent, LONG viewportExtent, UINT targetDpi, UINT outputDpi) {
  if (!sourceExtent || viewportExtent <= 0) return 0;
  const UINT safeOutputDpi = outputDpi ? outputDpi : 96;
  const UINT safeTargetDpi = targetDpi ? targetDpi : safeOutputDpi;
  const long long sourcePixel = (static_cast<long long>(coordinate) * sourceExtent) / viewportExtent;
  const long long targetExtent = (static_cast<long long>(sourceExtent) * safeTargetDpi) / safeOutputDpi;
  const long long targetPixel = (sourcePixel * safeTargetDpi) / safeOutputDpi;
  return static_cast<LONG>((std::clamp)(targetPixel, 0LL, (std::max)(0LL, targetExtent - 1)));
}

HWND childInputTarget(HWND root, LPARAM rootClientPoint, LPARAM& childClientPoint) {
  POINT point{GET_X_LPARAM(rootClientPoint), GET_Y_LPARAM(rootClientPoint)};
  HWND target = root;
  for (;;) {
    HWND child = ChildWindowFromPointEx(target, point,
        CWP_SKIPINVISIBLE | CWP_SKIPDISABLED | CWP_SKIPTRANSPARENT);
    if (!child || child == target) break;
    POINT childPoint = point;
    SetLastError(ERROR_SUCCESS);
    if (MapWindowPoints(target, child, &childPoint, 1) == 0 && GetLastError() != ERROR_SUCCESS) break;
    target = child;
    point = childPoint;
  }
  childClientPoint = MAKELPARAM(static_cast<SHORT>(point.x), static_cast<SHORT>(point.y));
  return target;
}

bool mapOverlayPoint(HWND hwnd, LPARAM lparam, LPARAM& mapped, bool clampPoint = false, HWND* inputTarget = nullptr) {
  if (!g_mouse.game || g_mouse.viewport.right <= g_mouse.viewport.left || g_mouse.viewport.bottom <= g_mouse.viewport.top ||
      !g_mouse.sourceWidth || !g_mouse.sourceHeight) return false;
  POINT point{GET_X_LPARAM(lparam), GET_Y_LPARAM(lparam)};
  RECT client{};
  if (!GetClientRect(hwnd, &client)) return false;
  POINT origin{client.left, client.top};
  if (!ClientToScreen(hwnd, &origin)) return false;
  point.x += origin.x; point.y += origin.y;
  if (!g_cursorTransform.active() && (point.x < g_mouse.viewport.left || point.x >= g_mouse.viewport.right ||
      point.y < g_mouse.viewport.top || point.y >= g_mouse.viewport.bottom)) {
    if (!clampPoint) return false;
    point.x = (std::clamp)(point.x, g_mouse.viewport.left, g_mouse.viewport.right - 1);
    point.y = (std::clamp)(point.y, g_mouse.viewport.top, g_mouse.viewport.bottom - 1);
  }
  const LONG x = point.x - g_mouse.viewport.left;
  const LONG y = point.y - g_mouse.viewport.top;
  const UINT outputDpi = GetDpiForWindow(hwnd);
  const UINT targetDpi = GetDpiForWindow(g_mouse.game);
  POINT actual{};
  const bool mappedCursor = g_cursorTransform.active() && GetCursorPos(&actual) && ScreenToClient(g_mouse.game, &actual);
  if (g_cursorTransform.active() && !mappedCursor) return false;
  const LONG clientX = mappedCursor ? actual.x : mapInputAxis(x, g_mouse.sourceWidth, g_mouse.viewport.right - g_mouse.viewport.left, targetDpi, outputDpi);
  const LONG clientY = mappedCursor ? actual.y : mapInputAxis(y, g_mouse.sourceHeight, g_mouse.viewport.bottom - g_mouse.viewport.top, targetDpi, outputDpi);
  mapped = MAKELPARAM(static_cast<SHORT>(clientX), static_cast<SHORT>(clientY));
  if (inputTarget) {
    LPARAM childPoint{};
    HWND target = childInputTarget(g_mouse.game, mapped, childPoint);
    // Keep a pressed gesture on its original recipient, matching normal
    // mouse capture when the pointer moves across child-window boundaries.
    if (g_mouse.buttons && g_mouse.inputTarget && IsWindow(g_mouse.inputTarget)) {
      POINT screenPoint{clientX, clientY};
      ClientToScreen(g_mouse.game, &screenPoint);
      ScreenToClient(g_mouse.inputTarget, &screenPoint);
      childPoint = MAKELPARAM(static_cast<SHORT>(screenPoint.x), static_cast<SHORT>(screenPoint.y));
      target = g_mouse.inputTarget;
    }
    *inputTarget = target;
    mapped = childPoint;
  }
  return true;
}

void forwardMouse(HWND overlay, UINT message, WPARAM wparam, LPARAM lparam, bool clampPoint = false) {
  if (!g_mouse.game || !IsWindow(g_mouse.game)) return;
  LPARAM mapped{};
  HWND target = g_mouse.game;
  if (message == WM_MOUSEWHEEL || message == WM_MOUSEHWHEEL) {
    POINT p{GET_X_LPARAM(lparam), GET_Y_LPARAM(lparam)};
    ScreenToClient(overlay, &p);
    mapped = MAKELPARAM(static_cast<SHORT>(p.x), static_cast<SHORT>(p.y));
    if (!mapOverlayPoint(overlay, mapped, mapped, clampPoint, &target)) return;
    POINT targetPoint{GET_X_LPARAM(mapped), GET_Y_LPARAM(mapped)};
    ClientToScreen(target, &targetPoint);
    mapped = MAKELPARAM(static_cast<SHORT>(targetPoint.x), static_cast<SHORT>(targetPoint.y));
  } else if (!mapOverlayPoint(overlay, lparam, mapped, clampPoint, &target)) return;
  g_mouseDispatcher.enqueue({target, message, wparam, mapped, false, g_mouse.game, g_mouse.gamePid});
}

void clearMouseForwarding(HWND overlay) {
  if (!overlay) return;
  g_mouse.buttons = 0;
  g_mouseDispatcher.clearAndRelease(g_mouse.game, g_mouse.gamePid);
  g_mouse.inputTarget = nullptr;
  if (GetCapture() == overlay) ReleaseCapture();
  g_mouse.game = nullptr; g_mouse.viewport = {}; g_mouse.sourceWidth = g_mouse.sourceHeight = 0;
  g_mouse.gamePid = 0;
}

void error(const std::string& text) {
  std::lock_guard<std::mutex> lock(g_outputMutex);
  std::cerr << "ERROR " << text << std::endl;
}

void warning(const std::string& text) {
  std::lock_guard<std::mutex> lock(g_outputMutex);
  std::cerr << "WARN " << text << std::endl;
}

bool environmentFlagEnabled(const wchar_t* name) {
  wchar_t value[2]{};
  return GetEnvironmentVariableW(name, value, 2) == 1 && value[0] == L'1';
}

// The timestamp prefix is a CLI-only diagnostic. The environment is
// intentionally not consulted: this process is launched by the app with the
// app's environment, and a managed launch must not be able to poison the
// READY/ACTIVE/IDLE protocol records.
bool timestampPrefixEnabled(bool cliFlag) { return cliFlag; }

std::string formatLogTimestamp(const SYSTEMTIME& wall, unsigned long long monotonicMs) {
  char text[40]{};
  std::snprintf(text, sizeof(text), "[%02u:%02u:%02u.%03u +%llums] ",
      wall.wHour, wall.wMinute, wall.wSecond, wall.wMilliseconds, monotonicMs);
  return text;
}

// Pure form so --probe-log-timestamp can pin both the enabled and the
// byte-identical disabled output without a clock or a device.
std::string statusText(const std::string& text, bool timestamps, const SYSTEMTIME& wall, unsigned long long monotonicMs) {
  return timestamps ? formatLogTimestamp(wall, monotonicMs) + text : text;
}

unsigned long long logMonotonicMs() {
  static const double frequency = [] { LARGE_INTEGER value{}; QueryPerformanceFrequency(&value); return static_cast<double>(value.QuadPart); }();
  LARGE_INTEGER now{};
  QueryPerformanceCounter(&now);
  return static_cast<unsigned long long>((now.QuadPart - g_logStartQpc) * 1000.0 / frequency);
}

void statusLine(const std::string& text) {
  std::lock_guard<std::mutex> lock(g_outputMutex);
  if (!g_logTimestampsEnabled) { std::cout << text << std::endl; return; }
  SYSTEMTIME wall{};
  GetLocalTime(&wall);
  std::cout << statusText(text, true, wall, logMonotonicMs()) << std::endl;
}

std::string formatFixed(double value, int decimals) {
  std::ostringstream text;
  text.setf(std::ios::fixed);
  text.precision(decimals);
  text << value;
  return text.str();
}

std::string formatHex(HRESULT hr) {
  char text[16]{};
  std::snprintf(text, sizeof(text), "0x%08lX", static_cast<unsigned long>(hr));
  return text;
}

// --------------------------------------------------------------- presenter selection
// Two presenters share the same window class and render path:
//   flip   - WS_EX_NOREDIRECTIONBITMAP HWND with a FLIP_DISCARD HWND swap chain.
//   legacy - the composed/legacy presenter the product shipped with.
// Selection is pure so --probe-presenter-selection can pin it without a device.
enum class PresenterPreference { Auto, Flip, Legacy };
enum class PresenterPath { Legacy, Flip };

constexpr char kPresenterFlipLine[] =
    "INFO PRESENTER path=flip-discard-hwnd buffers=2 latency=2 syncInterval=0 waitable=true layered=false";
constexpr char kPresenterReasonAutoLegacy[] = "auto-legacy-default";
constexpr char kPresenterReasonRequested[] = "legacy-requested";
constexpr char kPresenterReasonCreate[] = "flip-create-failed";
constexpr char kPresenterReasonLatency[] = "flip-latency-mismatch";
constexpr char kPresenterReasonTargets[] = "flip-rtv-failed";

bool parsePresenterPreference(std::string_view text, PresenterPreference& preference) {
  if (text == "auto") { preference = PresenterPreference::Auto; return true; }
  if (text == "flip") { preference = PresenterPreference::Flip; return true; }
  if (text == "legacy") { preference = PresenterPreference::Legacy; return true; }
  return false;
}

// The environment may only select the shipped presenter. Flip is a CLI-only
// diagnostic and must never be reachable from an inherited environment.
bool parsePresenterEnvironment(std::string_view text, PresenterPreference& preference) {
  if (text == "auto") { preference = PresenterPreference::Auto; return true; }
  if (text == "legacy") { preference = PresenterPreference::Legacy; return true; }
  return false;
}

struct PresenterChoice {
  PresenterPreference preference{PresenterPreference::Auto};
  const char* source{"default"};
  bool valid{true};
};

// Precedence: CLI flag, then ARC_POWER_PRESENTER, then the default auto. The
// CLI is the only source that may request the diagnostic flip presenter.
PresenterChoice presenterChoice(std::string_view cliValue, bool cliPresent,
    std::string_view envValue, bool envPresent) {
  PresenterChoice choice;
  if (cliPresent) {
    choice.source = "cli";
    if (!parsePresenterPreference(cliValue, choice.preference)) choice.valid = false;
    return choice;
  }
  if (envPresent) {
    choice.source = "env";
    if (!parsePresenterEnvironment(envValue, choice.preference)) choice.valid = false;
    return choice;
  }
  return choice;
}

struct PresenterDecision {
  PresenterPath path{PresenterPath::Legacy};
  const char* reason{kPresenterReasonRequested};
  bool fallback{};  // reserved: no production path degrades after choosing flip
  bool fatal{};     // an explicit flip request could not be honoured
};

// The default and legacy both ship the legacy composed presenter. Auto never
// probes flip: a flip attempt happens only for an explicit
// PresenterPreference::Flip, so no default, environment or fallback path can
// reach it.
bool presenterRequiresFlip(PresenterPreference preference) {
  return preference == PresenterPreference::Flip;
}

PresenterDecision decidePresenter(PresenterPreference preference, HRESULT flipHr, const char* flipFailureReason) {
  if (presenterRequiresFlip(preference)) {
    if (SUCCEEDED(flipHr))
      return PresenterDecision{PresenterPath::Flip, "flip-discard-hwnd", false, false};
    return PresenterDecision{PresenterPath::Flip, flipFailureReason, false, true};
  }
  return PresenterDecision{PresenterPath::Legacy,
      preference == PresenterPreference::Auto ? kPresenterReasonAutoLegacy : kPresenterReasonRequested,
      false, false};
}

// Shared by the command line parser and the device-free probes: --name=value.
bool probeValue(std::wstring_view argument, std::wstring_view name, std::wstring_view& value) {
  if (argument.size() <= name.size() || argument.substr(0, name.size()) != name) return false;
  value = argument.substr(name.size());
  return true;
}

// --------------------------------------------------------------- capture selection
// The SCALE (AIS) path is window-scoped and takes frames only from
// Windows.Graphics.Capture. Desktop Duplication (dda) is the legacy SET route
// and is refused for SCALE: it starves the game's presentation path and has
// reproduced a GPU crash on Intel Arc (docs/sharpening-dda-diagnostics-2026-12-09.md).
// Selection is pure so --probe-presenter-selection can pin it without a device
// or a capture session.
enum class CapturePreference { Auto, Wgc, Dda };
// None is a diagnostic cell that starts no capture at all (overlay-only).
enum class CaptureRoute { None, Wgc, Dda };
// Which product route the command in hand would take frames from.
enum class CaptureContext { ScaleWindow, LegacySet };

constexpr char kCaptureReasonRequested[] = "requested";
constexpr char kCaptureReasonAutoScale[] = "auto-scale-window-capture";
constexpr char kCaptureReasonLegacyDefault[] = "legacy-set-desktop-duplication";
constexpr char kCaptureReasonLegacyFallback[] = "legacy-set-has-no-window-capture";
constexpr char kCaptureReasonScaleDdaRefused[] = "scale-desktop-duplication-refused";
// Reported once per run when a SCALE command asked for Desktop Duplication.
// Visible on stderr because a silent fallback is how the crash was reached.
constexpr char kCaptureScaleDdaRefusalWarning[] =
    "CAPTURE requested=dda applied=wgc reason=scale-desktop-duplication-refused; "
    "Desktop Duplication is disabled for window scaling because it starves the game's "
    "presentation path and has reproduced a GPU crash on Intel Arc; window capture will be used instead";

bool parseCapturePreference(std::string_view text, CapturePreference& preference) {
  if (text == "auto") { preference = CapturePreference::Auto; return true; }
  if (text == "wgc") { preference = CapturePreference::Wgc; return true; }
  if (text == "dda") { preference = CapturePreference::Dda; return true; }
  return false;
}

struct CaptureChoice {
  CapturePreference preference{CapturePreference::Auto};
  const char* source{"default"};
  bool valid{true};
};

// Precedence: CLI flag, then ARC_POWER_CAPTURE, then the default (auto). An
// unknown value is not fatal: the caller reports it and auto applies.
CaptureChoice captureChoice(std::string_view cliValue, bool cliPresent,
    std::string_view envValue, bool envPresent) {
  CaptureChoice choice;
  if (cliPresent) {
    choice.source = "cli";
    if (!parseCapturePreference(cliValue, choice.preference)) choice.valid = false;
    return choice;
  }
  if (envPresent) {
    choice.source = "env";
    if (!parseCapturePreference(envValue, choice.preference)) choice.valid = false;
    return choice;
  }
  return choice;
}

struct CaptureDecision {
  CaptureRoute route{CaptureRoute::Wgc};
  CapturePreference requested{CapturePreference::Auto};
  const char* reason{kCaptureReasonRequested};
  bool fallback{};  // the requested route could not be honoured
};

// The single resolver for the capture route. Desktop Duplication is refused for
// SCALE: it starves the game's presentation path and has reproduced a GPU crash
// on Intel Arc. The refusal lives here, not in a caller, so no code path can
// select DDA for SCALE. The legacy SET route is desktop-scoped and keeps DDA
// exactly as before; --capture=wgc there still falls back and says why.
CaptureDecision decideCapture(CapturePreference preference, CaptureContext context) {
  if (context == CaptureContext::LegacySet) {
    const bool fallback = preference == CapturePreference::Wgc;
    return CaptureDecision{CaptureRoute::Dda, preference,
        fallback ? kCaptureReasonLegacyFallback : kCaptureReasonLegacyDefault, fallback};
  }
  if (preference == CapturePreference::Dda)
    return CaptureDecision{CaptureRoute::Wgc, preference, kCaptureReasonScaleDdaRefused, true};
  return CaptureDecision{CaptureRoute::Wgc, preference,
      preference == CapturePreference::Auto ? kCaptureReasonAutoScale : kCaptureReasonRequested, false};
}

// Non-null only when decideCapture refused a request, so the run path reports
// each refusal once and --probe-presenter-selection can pin the exact text.
const char* captureRefusalWarning(const CaptureDecision& decision) {
  return std::string_view(decision.reason) == kCaptureReasonScaleDdaRefused
      ? kCaptureScaleDdaRefusalWarning : nullptr;
}

const char* captureRouteName(CaptureRoute route) {
  if (route == CaptureRoute::None) return "none";
  return route == CaptureRoute::Dda ? "dda" : "wgc";
}

// Pure compatibility check for the diagnostic presenter probe. A mode must not
// run and relabel a capture request it cannot honour; it is rejected as an
// invalid cell instead. Nullptr means compatible.
const char* probeCaptureRejection(bool overlayOnly, bool captureMode, CapturePreference preference) {
  if (overlayOnly && preference != CapturePreference::Auto) return "capture-unavailable-overlay-only";
  if (captureMode && preference == CapturePreference::Dda) return "capture-dda-not-supported-by-probe";
  return nullptr;
}

const char* capturePreferenceName(CapturePreference preference) {
  if (preference == CapturePreference::Wgc) return "wgc";
  if (preference == CapturePreference::Dda) return "dda";
  return "auto";
}

// Appended to every INFO PRESENTER line so a run always states both choices.
// An unhonoured request also states what was asked for and why it changed.
std::string captureReportSuffix(const CaptureDecision& decision) {
  std::string text = " capture=";
  text += captureRouteName(decision.route);
  if (decision.fallback) {
    text += " captureRequested=";
    text += capturePreferenceName(decision.requested);
    text += " captureReason=";
    text += decision.reason;
  }
  return text;
}

std::string presenterReportLine(PresenterPath path, const char* reason, HRESULT hr,
    const CaptureDecision& capture) {
  if (path == PresenterPath::Flip) return std::string(kPresenterFlipLine) + captureReportSuffix(capture);
  return std::string("INFO PRESENTER path=legacy-composition reason=") + reason + " hr=" + formatHex(hr)
      + captureReportSuffix(capture);
}

// --------------------------------------------------------------- presenter tuning
// Two diagnostic levers for the shipped legacy composition presenter on the WGC
// path. Both are inert by default and are resolved exactly like the presenter
// and capture overrides: CLI, then environment, then the default. An invalid
// value is never fatal; it warns and falls back to the default.
constexpr int kDefaultFrameLatency = 2;
constexpr bool kDefaultNewestOnly = false;

bool parseFrameLatency(std::string_view text, int& latency) {
  if (text == "1") { latency = 1; return true; }
  if (text == "2") { latency = 2; return true; }
  return false;
}

struct FrameLatencyChoice {
  int latency{kDefaultFrameLatency};
  const char* source{"default"};
  bool valid{true};
};

FrameLatencyChoice frameLatencyChoice(std::string_view cliValue, bool cliPresent,
    std::string_view envValue, bool envPresent) {
  FrameLatencyChoice choice;
  if (cliPresent) {
    choice.source = "cli";
    if (!parseFrameLatency(cliValue, choice.latency)) choice.valid = false;
    return choice;
  }
  if (envPresent) {
    choice.source = "env";
    if (!parseFrameLatency(envValue, choice.latency)) choice.valid = false;
    return choice;
  }
  return choice;
}

const char* frameLatencyWarningText(bool cli) {
  return cli ? "--frame-latency expects 1|2; using the default 2"
             : "ARC_POWER_FRAME_LATENCY expects 1|2; using the default 2";
}

bool parseNewestOnly(std::string_view text, bool& newestOnly) {
  if (text == "0") { newestOnly = false; return true; }
  if (text == "1") { newestOnly = true; return true; }
  return false;
}

struct NewestOnlyChoice {
  bool newestOnly{kDefaultNewestOnly};
  const char* source{"default"};
  bool valid{true};
};

NewestOnlyChoice newestOnlyChoice(std::string_view cliValue, bool cliPresent,
    std::string_view envValue, bool envPresent) {
  NewestOnlyChoice choice;
  if (cliPresent) {
    choice.source = "cli";
    if (!parseNewestOnly(cliValue, choice.newestOnly)) choice.valid = false;
    return choice;
  }
  if (envPresent) {
    choice.source = "env";
    if (!parseNewestOnly(envValue, choice.newestOnly)) choice.valid = false;
    return choice;
  }
  return choice;
}

const char* newestOnlyWarningText(bool cli) {
  return cli ? "--newest-only expects 0|1; using the default 0"
             : "ARC_POWER_NEWEST_ONLY expects 0|1; using the default 0";
}

// --------------------------------------------------------------- present cadence
// Third diagnostic lever for the same legacy WGC presenter. "source" is today's
// behaviour: one present per captured frame, paced by the frame-latency
// waitable. "display" decouples the two: the shader still runs only when a new
// capture arrives, but a display tick re-presents the already-sharpened texture
// even when no new frame exists, so the visible series follows the compositor
// instead of the capture source.
enum class PresentCadence { Source, Display };

constexpr PresentCadence kDefaultPresentCadence = PresentCadence::Source;

bool parsePresentCadence(std::string_view text, PresentCadence& cadence) {
  if (text == "source") { cadence = PresentCadence::Source; return true; }
  if (text == "display") { cadence = PresentCadence::Display; return true; }
  return false;
}

const char* presentCadenceName(PresentCadence cadence) {
  return cadence == PresentCadence::Display ? "display" : "source";
}

struct PresentCadenceChoice {
  PresentCadence cadence{kDefaultPresentCadence};
  const char* source{"default"};
  bool valid{true};
};

PresentCadenceChoice presentCadenceChoice(std::string_view cliValue, bool cliPresent,
    std::string_view envValue, bool envPresent) {
  PresentCadenceChoice choice;
  if (cliPresent) {
    choice.source = "cli";
    if (!parsePresentCadence(cliValue, choice.cadence)) choice.valid = false;
    return choice;
  }
  if (envPresent) {
    choice.source = "env";
    if (!parsePresentCadence(envValue, choice.cadence)) choice.valid = false;
    return choice;
  }
  return choice;
}

const char* presentCadenceWarningText(bool cli) {
  return cli ? "--present-cadence expects source|display; using the default source"
             : "ARC_POWER_PRESENT_CADENCE expects source|display; using the default source";
}

// What one loop iteration may do once a presentation slot and a capture drain
// are both resolved. Kept pure so the device-free probe can drive a synthetic
// tick sequence through the same decision the product loop takes: a display
// cadence tick re-presents the existing image instead of re-running the shader.
enum class CadenceAction { Wait, Render, PresentDuplicate };

CadenceAction cadenceAction(PresentCadence cadence, bool captureAvailable, bool hasRenderedContent) {
  if (captureAvailable) return CadenceAction::Render;
  if (cadence == PresentCadence::Display && hasRenderedContent) return CadenceAction::PresentDuplicate;
  return CadenceAction::Wait;
}

// Appended to the legacy presenter line on the paced WGC path. "latency" is the
// value read back with GetMaximumFrameLatency, not the request; waitable states
// whether the swap chain was created with the waitable flag (required for the
// latency to pace admission).
std::string presenterTuningSuffix(int latency, bool waitable, bool newestOnly,
    PresentCadence cadence) {
  return std::string(" latency=") + std::to_string(latency)
      + " waitable=" + (waitable ? "true" : "false")
      + " newestOnly=" + (newestOnly ? "1" : "0")
      + " cadence=" + presentCadenceName(cadence);
}

// Hit testing for the flip presenter lives in WM_NCHITTEST; SetWindowRgn stays
// on the legacy path only because it forces composition.
struct OverlayHitState {
  RECT region{};
  bool flipPresenter{};
  bool interactive{};
};
OverlayHitState g_overlayHit;

// Resolved once in wmain from --presenter / ARC_POWER_PRESENTER / the default.
PresenterPreference g_presenterPreference{PresenterPreference::Auto};
// Resolved once in wmain from --capture / ARC_POWER_CAPTURE / the default.
CapturePreference g_capturePreference{CapturePreference::Auto};
// Resolved once in wmain from --frame-latency / ARC_POWER_FRAME_LATENCY.
// Applies to the legacy composition presenter on the WGC path only.
int g_frameLatency{2};
// Resolved once in wmain from --newest-only / ARC_POWER_NEWEST_ONLY. When set,
// the WGC path drains every queued capture and renders only the newest one.
bool g_newestOnly{false};
// Resolved once in wmain from --present-cadence / ARC_POWER_PRESENT_CADENCE.
// Applies to the legacy composition presenter on the WGC path only.
PresentCadence g_presentCadence{kDefaultPresentCadence};

bool isInsideFlipHitRegion(LONG x, LONG y) {
  return g_overlayHit.flipPresenter && g_overlayHit.interactive
      && x >= g_overlayHit.region.left && x < g_overlayHit.region.right
      && y >= g_overlayHit.region.top && y < g_overlayHit.region.bottom;
}

// Counters shared by the product path and the pacing probe. "abandoned" counts
// rendered/admitted frames that were permanently discarded without a successful
// Present. "admissionDepthMax" is the helper's own software admission depth
// (frames admitted but not yet released); it is NOT the DXGI/DWM queue depth.
struct PresentPacing {
  unsigned long long presented{}, abandoned{}, stillDrawing{}, failures{}, occluded{};
  // Captured frames that a newer frame replaced before the shader pass. This is
  // never an "abandoned" frame: it was never admitted, rendered or presented.
  // Counted for --newest-only=1 and for every --present-cadence=display run,
  // which never queues more than one pending render.
  unsigned long long superseded{};
  // Presents that re-displayed the already-rendered texture because no new
  // capture existed. Never a shader pass, never a superseded capture, and never
  // an abandoned frame: the image was admitted, rendered and accepted.
  unsigned long long duplicatePresents{};
  unsigned pendingDepth{}, admissionDepthMax{};
};

// Records one software admission. Tests and the product path both use this so
// the maximum is derived, never seeded.
void noteAdmission(PresentPacing& pacing) {
  ++pacing.pendingDepth;
  if (pacing.pendingDepth > pacing.admissionDepthMax) pacing.admissionDepthMax = pacing.pendingDepth;
}

enum class PresentApply { Presented, Deferred, DeviceLost };

PresentApply applyPresentResult(HRESULT hr, PresentPacing& pacing) {
  const auto releaseAdmission = [&pacing] { if (pacing.pendingDepth) --pacing.pendingDepth; };
  if (hr == DXGI_ERROR_DEVICE_REMOVED || hr == DXGI_ERROR_DEVICE_RESET) {
    ++pacing.failures; ++pacing.abandoned; releaseAdmission();
    return PresentApply::DeviceLost;
  }
  if (hr == DXGI_ERROR_WAS_STILL_DRAWING) {
    // The flip path presents with Present(0, 0); a full queue blocks instead of
    // rejecting. Were the driver to reject anyway, the frame stays admitted so
    // the next iteration re-presents it - never abandoned.
    ++pacing.stillDrawing;
    return PresentApply::Deferred;
  }
  if (hr == DXGI_STATUS_OCCLUDED) {
    // Success code, but nothing reached the display: reported separately and
    // never counted as a present.
    ++pacing.occluded; releaseAdmission();
    return PresentApply::Presented;
  }
  if (FAILED(hr)) {
    // A generic Present failure consumed the frame without displaying it. That
    // is a discard and must be counted, not hidden behind a redraw.
    ++pacing.failures; ++pacing.abandoned; releaseAdmission();
    return PresentApply::Deferred;
  }
  ++pacing.presented; releaseAdmission();
  return PresentApply::Presented;
}

LRESULT CALLBACK overlayProc(HWND hwnd, UINT message, WPARAM wparam, LPARAM lparam) {
  if (g_cursorTransform.handleRedraw(message)) return 0;
  if (message == WM_MOUSEACTIVATE) return MA_NOACTIVATE;
  if (message == WM_NCHITTEST && g_overlayHit.flipPresenter) {
    // The flip presenter cannot carry a window region without composition, so
    // pass-through is decided here: AIS stays click-through, ASR accepts input
    // only inside the scaled hit region.
    POINT point{GET_X_LPARAM(lparam), GET_Y_LPARAM(lparam)};
    if (!ScreenToClient(hwnd, &point)) return HTTRANSPARENT;
    return isInsideFlipHitRegion(point.x, point.y) ? HTCLIENT : HTTRANSPARENT;
  }
  if (message == WM_SETCURSOR && LOWORD(lparam) == HTCLIENT) {
    // The overlay does not own the game's cursor. Explicitly reset it to the
    // normal pointer so a wait cursor set by the background game cannot stick
    // over the scaled output while the overlay is the hit-test window.
    SetCursor(g_cursorTransform.active() ? nullptr : LoadCursorW(nullptr, MAKEINTRESOURCEW(32512)));
    return TRUE;
  }
  if (message == WM_CAPTURECHANGED && reinterpret_cast<HWND>(lparam) != hwnd) {
    if (g_mouse.buttons) clearMouseForwarding(hwnd);
    return 0;
  }
  if (message == WM_MOUSEMOVE) { forwardMouse(hwnd, message, wparam, lparam); return 0; }
  if (message == WM_LBUTTONDOWN || message == WM_RBUTTONDOWN || message == WM_MBUTTONDOWN || message == WM_XBUTTONDOWN) {
    LPARAM mapped{};
    HWND target{};
    if (mapOverlayPoint(hwnd, lparam, mapped, false, &target)) {
      if (GetCapture() != hwnd) SetCapture(hwnd);
      unsigned button = message == WM_LBUTTONDOWN ? kLeft : message == WM_RBUTTONDOWN ? kRight :
          message == WM_MBUTTONDOWN ? kMiddle : (GET_XBUTTON_WPARAM(wparam) == XBUTTON1 ? kX1 : kX2);
      g_mouse.buttons |= button;
      g_mouse.inputTarget = target;
      g_mouseDispatcher.enqueue({target, message, wparam, mapped, false, g_mouse.game, g_mouse.gamePid});
    }
    return message == WM_XBUTTONDOWN ? TRUE : 0;
  }
  if (message == WM_LBUTTONUP || message == WM_RBUTTONUP || message == WM_MBUTTONUP || message == WM_XBUTTONUP) {
    unsigned button = message == WM_LBUTTONUP ? kLeft : message == WM_RBUTTONUP ? kRight :
        message == WM_MBUTTONUP ? kMiddle : (GET_XBUTTON_WPARAM(wparam) == XBUTTON1 ? kX1 : kX2);
    if (g_mouse.buttons & button) {
      forwardMouse(hwnd, message, wparam, lparam, true);
      g_mouse.buttons &= ~button;
      if (!g_mouse.buttons && GetCapture() == hwnd) ReleaseCapture();
    }
    return message == WM_XBUTTONUP ? TRUE : 0;
  }
  if (message == WM_MOUSEWHEEL || message == WM_MOUSEHWHEEL) {
    forwardMouse(hwnd, message, wparam, lparam); return 0;
  }
  return DefWindowProcW(hwnd, message, wparam, lparam);
}

bool parseUnsignedDecimal(std::string_view text, unsigned long long maximum, unsigned long long& value) {
  if (text.empty()) return false;
  value = 0;
  for (char digit : text) {
    if (digit < '0' || digit > '9') return false;
    const unsigned part = static_cast<unsigned>(digit - '0');
    if (part > maximum) return false;
    if (value > (maximum - part) / 10) return false;
    value = value * 10 + part;
  }
  return true;
}

bool parseAsrCommand(const std::string& line, DWORD& pid, unsigned long long& creation) {
  std::istringstream input(line);
  std::string verb, pidText, creationText, extra;
  unsigned long long parsedPid{};
  if (!(input >> verb >> pidText) || verb != "ASR" || !parseUnsignedDecimal(pidText, MAXDWORD, parsedPid)) return false;
  pid = static_cast<DWORD>(parsedPid);
  creation = 0;
  if (pid == 0) return !(input >> extra);
  if (!(input >> creationText) || !parseUnsignedDecimal(creationText, ULLONG_MAX, creation) || creation == 0) return false;
  return !(input >> extra);
}

bool parseStopCommand(const std::string& line) {
  std::istringstream input(line);
  std::string verb, extra;
  return (input >> verb) && verb == "STOP" && !(input >> extra);
}

bool parseScaleCommand(const std::string& line, DWORD& pid, unsigned long long& creation, bool& upscale, int& percent) {
  std::istringstream input(line);
  std::string verb, pidText, creationText, upscaleText, percentText, extra;
  unsigned long long parsedPid{}, parsedCreation{}, parsedUpscale{}, parsedPercent{};
  if (!(input >> verb >> pidText >> creationText >> upscaleText >> percentText) || verb != "SCALE"
      || (input >> extra) || !parseUnsignedDecimal(pidText, MAXDWORD, parsedPid)
      || !parseUnsignedDecimal(creationText, ULLONG_MAX, parsedCreation)
      || !parseUnsignedDecimal(upscaleText, 1, parsedUpscale)
      || !parseUnsignedDecimal(percentText, 100, parsedPercent)) return false;
  if (parsedPid == 0) {
    if (parsedCreation || parsedUpscale || parsedPercent) return false;
  } else if (parsedCreation == 0 || (parsedUpscale == 0 && parsedPercent == 0)) return false;
  pid = static_cast<DWORD>(parsedPid);
  creation = parsedCreation;
  upscale = parsedUpscale != 0;
  percent = static_cast<int>(parsedPercent);
  return true;
}

bool nativeCommandParserProbe() {
  const auto accepts = [](const char* line, bool expected) {
    DWORD pid{}; unsigned long long creation{};
    const bool actual = parseAsrCommand(line, pid, creation);
    if (actual != expected) error(std::string("ASR parser probe mismatch for: ") + line);
    return actual == expected;
  };
  const auto acceptsScale = [](const char* line, bool expected) {
    DWORD pid{}; unsigned long long creation{}; bool upscale{}; int percent{};
    const bool actual = parseScaleCommand(line, pid, creation, upscale, percent);
    if (actual != expected) error(std::string("Scale parser probe mismatch for: ") + line);
    return actual == expected;
  };
  return accepts("ASR 0", true) && accepts("ASR 0 1", false) &&
      accepts("ASR 123 456", true) && accepts("ASR 123", false) &&
      accepts("ASR 123 ", false) && accepts("", false) &&
      accepts("ASR 123 -1", false) && accepts("ASR 123 18446744073709551616", false) &&
      accepts("ASR 123 0", false) && parseStopCommand("STOP") && !parseStopCommand("STOP extra") &&
      acceptsScale("SCALE 0 0 0 0", true) && acceptsScale("SCALE 123 456 1 50", true) &&
      acceptsScale("SCALE 123 456 0 50", true) && acceptsScale("SCALE 123 456 0 0", false) &&
      acceptsScale("SCALE 0 0 1 50", false) && acceptsScale("SCALE 123 0 1 50", false) &&
      acceptsScale("SCALE 123 456 2 50", false) && acceptsScale("SCALE 123 456 1 101", false);
}

// CPU-only probe: pins the CLI-only timestamp format and the disabled form that
// keeps READY/ACTIVE/IDLE parsing byte-identical. It also proves an inherited
// ARC_POWER_LOG_TIMESTAMPS cannot enable the prefix during a managed launch.
// No device is touched; the environment value it reads is restored afterwards.
bool nativeLogTimestampProbe() {
  SYSTEMTIME wall{}; wall.wHour = 12; wall.wMinute = 34; wall.wSecond = 56; wall.wMilliseconds = 789;
  const std::string ready = "READY screen-sharpen-v1";
  bool valid = formatLogTimestamp(wall, 1234) == "[12:34:56.789 +1234ms] ";
  valid = valid && statusText(ready, false, wall, 1234) == ready;
  valid = valid && statusText(ready, true, wall, 1234)
      == "[12:34:56.789 +1234ms] READY screen-sharpen-v1";
  SYSTEMTIME midnight{}; midnight.wHour = 0; midnight.wMinute = 0; midnight.wSecond = 5; midnight.wMilliseconds = 7;
  valid = valid && formatLogTimestamp(midnight, 0) == "[00:00:05.007 +0ms] ";

  wchar_t saved[8]{};
  const DWORD savedLength = GetEnvironmentVariableW(L"ARC_POWER_LOG_TIMESTAMPS", saved, static_cast<DWORD>(std::size(saved)));
  SetEnvironmentVariableW(L"ARC_POWER_LOG_TIMESTAMPS", L"1");
  // The raw environment read still sees the value...
  valid = valid && environmentFlagEnabled(L"ARC_POWER_LOG_TIMESTAMPS");
  // ...but it can never enable the prefix. Only the explicit CLI flag can.
  valid = valid && !timestampPrefixEnabled(false);
  valid = valid && timestampPrefixEnabled(true);
  valid = valid && !g_logTimestampsEnabled;
  if (savedLength && savedLength < std::size(saved)) SetEnvironmentVariableW(L"ARC_POWER_LOG_TIMESTAMPS", saved);
  else SetEnvironmentVariableW(L"ARC_POWER_LOG_TIMESTAMPS", nullptr);

  if (!valid) { error("log-timestamp probe failed"); return false; }
  std::cout << "log-timestamp-probe PASS enabled=\"" << formatLogTimestamp(wall, 1234)
      << "READY screen-sharpen-v1\" disabled=byte-identical env=ignored cli=--log-timestamps" << std::endl;
  return true;
}

#include "ArcPower.ThumbnailAsr.h"

// Resolved once in wmain from --asr-fill / ARC_POWER_ASR_FILL / the default.
// stretch is the default: it removes the letterbox bars and both axes still
// enlarge the image, at 11.1% anisotropy for 1440x900 into 1080p.
ThumbnailFill g_asrFill{ThumbnailFill::Stretch};

const char* asrFillName(ThumbnailFill fill) {
  switch (fill) {
    case ThumbnailFill::Stretch: return "stretch";
    case ThumbnailFill::Cover: return "cover";
    default: return "fit";
  }
}

struct AsrFillChoice { bool valid; ThumbnailFill fill; };

// Both the CLI and the environment are advisory: an invalid value warns and
// keeps the stretch default. The CLI wins over the environment.
AsrFillChoice asrFillChoice(std::string_view cli, bool cliPresent, std::string_view env, bool envPresent) {
  const auto parse = [](std::string_view text, ThumbnailFill& fill) {
    if (text == "fit") { fill = ThumbnailFill::Fit; return true; }
    if (text == "stretch") { fill = ThumbnailFill::Stretch; return true; }
    if (text == "cover") { fill = ThumbnailFill::Cover; return true; }
    return false;
  };
  ThumbnailFill fill = ThumbnailFill::Stretch;
  if (cliPresent) return {parse(cli, fill), fill};
  if (envPresent) return {parse(env, fill), fill};
  return {true, fill};
}

const char* asrFillWarningText(bool cliPresent) {
  return cliPresent ? "--asr-fill expects fit|stretch|cover; using stretch"
                    : "ARC_POWER_ASR_FILL expects fit|stretch|cover; using stretch";
}

// The GPU presenter draws the image through a viewport, so it cannot express
// cover's negative origin (a crop). Window capture keeps fit geometry there and
// says so once; stretch and fit are exact on every route.
ThumbnailFill gpuAsrFill() {
  return g_asrFill == ThumbnailFill::Cover ? ThumbnailFill::Fit : g_asrFill;
}

// The overlay's own rects are output-local; pointer geometry stays in screen
// pixels like every other cursor coordinate.
RECT outputLocalRect(const RECT& rect, const RECT& output) {
  RECT local = rect;
  OffsetRect(&local, -output.left, -output.top);
  return local;
}

ThumbnailPointerMap probeThumbnailMap() {
  return ThumbnailPointerMap::fit({0, 0, 1920, 1080}, {240, 66, 1680, 966});
}

bool thumbnailMappingProbe() {
  const auto map = probeThumbnailMap();
  const RECT fitted{96, 0, 1824, 1080};
  const auto leftMonitor = ThumbnailPointerMap::fit({-1920, 0, 0, 1080}, {-1680, 66, -240, 966});
  POINT client{};
  return EqualRect(&map.image, &fitted)
      && !map.toClient({95, 540}, client) && !map.toClient({1824, 540}, client)
      && map.toClient({96, 0}, client) && client.x == 0 && client.y == 0
      && map.toClient({1823, 1079}, client) && client.x == 1439 && client.y == 899
      && map.toClient({960, 540}, client) && client.x == 720 && client.y == 450
      && map.toClient({240, 66}, client) && client.x == 120 && client.y == 55
      && leftMonitor.toClient({-1440, 300}, client) && client.x == 320 && client.y == 250
      && map.toClient({1919, 1080}, client, true) && client.x == 1439 && client.y == 899;
}

// The three fills of the same 1440x900 client on a 1920x1080 output. One
// geometry supplies the image, the visible band, the host region and both
// per-axis scales, so a mismatch between the picture and the pointer shows up
// here instead of in a live game.
bool thumbnailFillMappingProbe() {
  const RECT output{0, 0, 1920, 1080}, source{240, 66, 1680, 966};
  const auto fit = ThumbnailPointerMap::fill(ThumbnailFill::Fit, output, source);
  const auto stretch = ThumbnailPointerMap::fill(ThumbnailFill::Stretch, output, source);
  const auto cover = ThumbnailPointerMap::fill(ThumbnailFill::Cover, output, source);
  const RECT fitted{96, 0, 1824, 1080}, stretched{0, 0, 1920, 1080}, covered{0, -60, 1920, 1140};
  const RECT fitHit = fit.hitRegion(), stretchHit = stretch.hitRegion(), coverHit = cover.hitRegion();
  POINT client{};
  const auto mapsTo = [&](const ThumbnailPointerMap& map, POINT hotspot, LONG x, LONG y) {
    POINT mapped{};
    return map.toClient(hotspot, mapped) && mapped.x == x && mapped.y == y;
  };
  const auto roundTrips = [](const ThumbnailPointerMap& map) {
    for (const POINT hotspot : {POINT{0, 0}, POINT{1919, 1079}, POINT{480, 300}, POINT{960, 540}, POINT{1234, 777}}) {
      // A point the fill rejects (a letterbox bar, a cropped band) has no
      // client position to round-trip through.
      if (!PtInRect(&map.visible, hotspot)) continue;
      POINT mapped{};
      if (!map.toClient(hotspot, mapped)) return false;
      const POINT back = map.toImage(mapped);
      if (std::abs(back.x - hotspot.x) > 1 || std::abs(back.y - hotspot.y) > 1) return false;
    }
    return true;
  };
  bool valid = EqualRect(&fit.image, &fitted) && EqualRect(&fit.visible, &fitted) && EqualRect(&fitHit, &fitted)
      && std::abs(fit.scaleX - 1.2) < 1e-9 && std::abs(fit.scaleY - 1.2) < 1e-9
      && EqualRect(&stretch.image, &stretched) && EqualRect(&stretch.visible, &output) && EqualRect(&stretchHit, &output)
      && std::abs(stretch.scaleX - 4.0 / 3.0) < 1e-9 && std::abs(stretch.scaleY - 6.0 / 5.0) < 1e-9
      && EqualRect(&cover.image, &covered) && EqualRect(&cover.visible, &output) && EqualRect(&coverHit, &output)
      && std::abs(cover.scaleX - 4.0 / 3.0) < 1e-9 && std::abs(cover.scaleY - 4.0 / 3.0) < 1e-9;
  // Stretch: the whole output, sx=4/3 and sy=6/5, no bars and no crop.
  valid = valid && mapsTo(stretch, {0, 0}, 0, 0) && mapsTo(stretch, {1919, 1079}, 1439, 899)
      && mapsTo(stretch, {480, 300}, 360, 250) && mapsTo(stretch, {960, 540}, 720, 450)
      && !stretch.toClient({1919, 1081}, client);
  // Cover: uniform 4/3, cropped to the output, so client rows are [45,855).
  valid = valid && mapsTo(cover, {0, 0}, 0, 45) && mapsTo(cover, {1919, 1079}, 1439, 854)
      && mapsTo(cover, {480, 300}, 360, 270)
      && !cover.toClient({480, -1}, client) && !cover.toClient({480, 1080}, client)
      && !cover.toClient({480, -30}, client)
      && !cover.toClient({480, 1140}, client);
  valid = valid && roundTrips(fit) && roundTrips(stretch) && roundTrips(cover);
  return valid;
}

// --asr-fill parsing: the default is stretch, the CLI wins over the
// environment, and a bad value warns instead of failing a managed launch.
bool asrFillSettingProbe() {
  const auto accepts = [](const char* cli, bool cliPresent, const char* env, bool envPresent, ThumbnailFill expected) {
    const AsrFillChoice choice = asrFillChoice(cli, cliPresent, env, envPresent);
    return choice.valid && choice.fill == expected;
  };
  const AsrFillChoice invalidCli = asrFillChoice("bogus", true, "cover", true);
  const AsrFillChoice invalidEnv = asrFillChoice("", false, "bogus", true);
  return accepts("fit", true, "cover", true, ThumbnailFill::Fit)
      && accepts("stretch", true, "fit", true, ThumbnailFill::Stretch)
      && accepts("cover", true, "", false, ThumbnailFill::Cover)
      && accepts("", false, "cover", true, ThumbnailFill::Cover)
      && accepts("", false, "", false, ThumbnailFill::Stretch)
      && !invalidCli.valid && invalidCli.fill == ThumbnailFill::Stretch
      && !invalidEnv.valid && invalidEnv.fill == ThumbnailFill::Stretch
      && std::string(asrFillWarningText(true)) == "--asr-fill expects fit|stretch|cover; using stretch"
      && std::string(asrFillWarningText(false)) == "ARC_POWER_ASR_FILL expects fit|stretch|cover; using stretch"
      && std::string(asrFillName(ThumbnailFill::Cover)) == "cover"
      && std::string(asrFillName(ThumbnailFill::Fit)) == "fit";
}

bool thumbnailStaleGeometryProbe() {
  const HWND game = reinterpret_cast<HWND>(static_cast<uintptr_t>(1));
  auto map = probeThumbnailMap();
  RECT live = map.source;
  auto sample = [&](RECT& result) { result = live; return true; };
  bool moveDuringConversion = true;
  auto convert = [&](POINT, POINT& point, bool) {
    if (moveDuringConversion) { OffsetRect(&live, 100, 0); moveDuringConversion = false; }
    point.x -= live.left; point.y -= live.top;
    return game;
  };
  MouseEvent event{};
  auto click = [&] { return thumbnailMouseEvent(map, {480, 300}, false, game, 42,
      WM_LBUTTONDOWN, MK_LBUTTON, sample, convert, event); };
  if (click() || click()) return false; // moved during conversion; stale on entry
  map = ThumbnailPointerMap::fit({0, 0, 1920, 1080}, live);
  return click() && event.lparam == MAKELPARAM(320, 250);
}

// --------------------------------------------------------- DWM fill probe
// Does DWM letterbox a thumbnail whose destination is the whole output, or
// stretch it? The two independent reviews disagreed and the documentation does
// not settle it, so measure it: a patterned 1440x900 source, a full-output
// destination, and the host's own pixels read back from the screen. No game,
// no overlay, no capture of anyone else's window; the two windows live for a
// fraction of a second and are always destroyed.
constexpr wchar_t kDwmFillSourceClass[] = L"ArcPowerDwmFillProbeSourceV1";
constexpr wchar_t kDwmFillHostClass[] = L"ArcPowerDwmFillProbeHostV1";

LRESULT CALLBACK dwmFillSourceProc(HWND hwnd, UINT message, WPARAM wparam, LPARAM lparam) {
  if (message == WM_ERASEBKGND) return 1;
  if (message != WM_PAINT) return DefWindowProcW(hwnd, message, wparam, lparam);
  PAINTSTRUCT paint{};
  HDC dc = BeginPaint(hwnd, &paint);
  RECT client{};
  GetClientRect(hwnd, &client);
  HBRUSH black = CreateSolidBrush(RGB(0, 0, 0));
  FillRect(dc, &client, black);
  DeleteObject(black);
  // Different spacings per axis make stretch, letterbox and crop separable:
  // 144 px becomes 192 stretched or 172.8 letterboxed, 90 px becomes 108
  // stretched or 120 cropped.
  HPEN pen = CreatePen(PS_SOLID, 1, RGB(255, 0, 255));
  HGDIOBJ previous = SelectObject(dc, pen);
  for (int x = 0; x < client.right; x += 144) { MoveToEx(dc, x, 0, nullptr); LineTo(dc, x, client.bottom); }
  for (int y = 0; y < client.bottom; y += 90) { MoveToEx(dc, 0, y, nullptr); LineTo(dc, client.right, y); }
  SelectObject(dc, previous);
  DeleteObject(pen);
  EndPaint(hwnd, &paint);
  return 0;
}

LRESULT CALLBACK dwmFillHostProc(HWND hwnd, UINT message, WPARAM wparam, LPARAM lparam) {
  return DefWindowProcW(hwnd, message, wparam, lparam);
}

// Lines of the probe pattern inside the captured host pixels. A pattern line
// spans the whole image, so it is found by counting matching pixels per column
// and per row: foreign magenta content does not reach half the image.
struct DwmFillLines { std::vector<int> columns, rows; size_t patternPixels{}; };

std::vector<int> dwmFillRunCentres(const std::vector<int>& hits, int threshold) {
  std::vector<int> centres;
  int run = -1;
  for (int i = 0; i <= static_cast<int>(hits.size()); ++i) {
    const bool line = i < static_cast<int>(hits.size()) && hits[static_cast<size_t>(i)] >= threshold;
    if (line && run < 0) run = i;
    if (!line && run >= 0) { centres.push_back((run + i - 1) / 2); run = -1; }
  }
  return centres;
}

DwmFillLines dwmFillLines(const std::vector<DWORD>& pixels, int width, int height) {
  std::vector<int> columnHits(static_cast<size_t>(width), 0), rowHits(static_cast<size_t>(height), 0);
  DwmFillLines lines;
  for (int y = 0; y < height; ++y) {
    const DWORD* row = &pixels[static_cast<size_t>(y) * width];
    for (int x = 0; x < width; ++x) {
      const DWORD pixel = row[x];
      const int red = (pixel >> 16) & 255, green = (pixel >> 8) & 255, blue = pixel & 255;
      if (red > 150 && green < 110 && blue > 150) {
        ++columnHits[static_cast<size_t>(x)];
        ++rowHits[static_cast<size_t>(y)];
        ++lines.patternPixels;
      }
    }
  }
  lines.columns = dwmFillRunCentres(columnHits, height / 2);
  lines.rows = dwmFillRunCentres(rowHits, width / 2);
  return lines;
}

double dwmFillSpacing(const std::vector<int>& centres) {
  if (centres.size() < 2) return 0.0;
  std::vector<int> gaps;
  for (size_t i = 1; i < centres.size(); ++i) gaps.push_back(centres[i] - centres[i - 1]);
  std::sort(gaps.begin(), gaps.end());
  return static_cast<double>(gaps[gaps.size() / 2]);
}

bool nativeDwmFillProbe() {
  const int sourceWidth = 1440, sourceHeight = 900;
  const int outputWidth = GetSystemMetrics(SM_CXSCREEN);
  const int outputHeight = GetSystemMetrics(SM_CYSCREEN);
  if (outputWidth <= 0 || outputHeight <= 0 || outputWidth < sourceWidth || outputHeight < sourceHeight) {
    error("dwm fill probe needs an output at least as large as its 1440x900 test source");
    return false;
  }
  WNDCLASSEXW sourceClass{sizeof(sourceClass)};
  sourceClass.style = 0;
  sourceClass.lpfnWndProc = dwmFillSourceProc;
  sourceClass.hInstance = GetModuleHandleW(nullptr);
  sourceClass.hbrBackground = nullptr;
  sourceClass.lpszClassName = kDwmFillSourceClass;
  WNDCLASSEXW hostClass{sizeof(hostClass)};
  hostClass.style = 0;
  hostClass.lpfnWndProc = dwmFillHostProc;
  hostClass.hInstance = GetModuleHandleW(nullptr);
  hostClass.hCursor = LoadCursorW(nullptr, MAKEINTRESOURCEW(32512));
  hostClass.lpszClassName = kDwmFillHostClass;
  if (!RegisterClassExW(&sourceClass) || !RegisterClassExW(&hostClass)) {
    error("dwm fill probe could not register its test window classes");
    return false;
  }
  HWND source = nullptr, host = nullptr;
  HTHUMBNAIL thumbnail = nullptr;
  HDC screen = nullptr, memory = nullptr;
  HBITMAP bitmap = nullptr;
  std::vector<DWORD> pixels;
  DwmFillLines lines;
  auto cleanup = [&] {
    if (thumbnail) DwmUnregisterThumbnail(thumbnail);
    if (bitmap) DeleteObject(bitmap);
    if (memory) DeleteDC(memory);
    if (screen) ReleaseDC(nullptr, screen);
    if (host && IsWindow(host)) DestroyWindow(host);
    if (source && IsWindow(source)) DestroyWindow(source);
    UnregisterClassW(kDwmFillHostClass, GetModuleHandleW(nullptr));
    UnregisterClassW(kDwmFillSourceClass, GetModuleHandleW(nullptr));
  };
  source = CreateWindowExW(WS_EX_TOOLWINDOW, kDwmFillSourceClass, L"",
      WS_POPUP, 0, 0, sourceWidth, sourceHeight, nullptr, nullptr, GetModuleHandleW(nullptr), nullptr);
  host = CreateWindowExW(WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_LAYERED, kDwmFillHostClass, L"",
      WS_POPUP, 0, 0, outputWidth, outputHeight, nullptr, nullptr, GetModuleHandleW(nullptr), nullptr);
  if (!source || !host) { error("dwm fill probe could not create its test windows"); cleanup(); return false; }
  if (!SetLayeredWindowAttributes(host, 0, 255, LWA_ALPHA) || !SetWindowDisplayAffinity(host, WDA_NONE)) {
    error("dwm fill probe could not prepare its host window"); cleanup(); return false;
  }
  ShowWindow(source, SW_SHOWNA);
  RedrawWindow(source, nullptr, nullptr, RDW_INVALIDATE | RDW_UPDATENOW | RDW_ALLCHILDREN);
  if (!SetWindowPos(host, HWND_TOPMOST, 0, 0, outputWidth, outputHeight,
          SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_FRAMECHANGED)) {
    error("dwm fill probe could not show its host window"); cleanup(); return false;
  }
  HRESULT registered = DwmRegisterThumbnail(host, source, &thumbnail);
  if (FAILED(registered) || !thumbnail) {
    error("dwm fill probe could not register its thumbnail (HRESULT " + std::to_string(static_cast<unsigned long>(registered)) + ")");
    cleanup(); return false;
  }
  DWM_THUMBNAIL_PROPERTIES properties{};
  properties.dwFlags = DWM_TNP_RECTDESTINATION | DWM_TNP_OPACITY | DWM_TNP_VISIBLE | DWM_TNP_SOURCECLIENTAREAONLY;
  properties.rcDestination = RECT{0, 0, outputWidth, outputHeight};
  properties.opacity = 255;
  properties.fVisible = TRUE;
  properties.fSourceClientAreaOnly = TRUE;
  if (FAILED(DwmUpdateThumbnailProperties(thumbnail, &properties))) {
    error("dwm fill probe could not set its thumbnail destination");
    cleanup(); return false;
  }
  DwmFlush();
  for (int settle = 0; settle < 25; ++settle) {
    MSG message{};
    while (PeekMessageW(&message, nullptr, 0, 0, PM_REMOVE)) {
      TranslateMessage(&message);
      DispatchMessageW(&message);
    }
    Sleep(10);
  }
  DwmFlush();

  BITMAPINFO info{};
  info.bmiHeader.biSize = sizeof(BITMAPINFOHEADER);
  info.bmiHeader.biWidth = outputWidth;
  info.bmiHeader.biHeight = -outputHeight; // top-down rows
  info.bmiHeader.biPlanes = 1;
  info.bmiHeader.biBitCount = 32;
  info.bmiHeader.biCompression = BI_RGB;
  screen = GetDC(nullptr);
  void* bits = nullptr;
  if (screen) bitmap = CreateDIBSection(screen, &info, DIB_RGB_COLORS, &bits, nullptr, 0);
  memory = screen ? CreateCompatibleDC(screen) : nullptr;
  HGDIOBJ previous = (memory && bitmap) ? SelectObject(memory, bitmap) : nullptr;
  const bool copied = previous && previous != HGDI_ERROR && bits
      && BitBlt(memory, 0, 0, outputWidth, outputHeight, screen, 0, 0, SRCCOPY | CAPTUREBLT);
  GdiFlush();
  if (copied) {
    pixels.assign(static_cast<DWORD*>(bits), static_cast<DWORD*>(bits) + static_cast<size_t>(outputWidth) * outputHeight);
    lines = dwmFillLines(pixels, outputWidth, outputHeight);
  }
  if (previous && previous != HGDI_ERROR) SelectObject(memory, previous);
  cleanup();

  if (!copied || lines.columns.size() < 3 || lines.rows.size() < 3) {
    // Report what the screen actually held: a black or foreign capture means
    // the desktop did not compose this probe's windows, not that DWM letterboxed.
    std::cout << "INFO DWM_FILL result=unmeasured copied=" << (copied ? 1 : 0)
        << " pixels=" << pixels.size() << " patternPixels=" << lines.patternPixels
        << " columns=" << lines.columns.size() << " rows=" << lines.rows.size()
        << " host=" << outputWidth << "x" << outputHeight << std::endl;
    error("dwm fill probe could not read a composed pattern back from its host window");
    return false;
  }
  const double columnSpacing = dwmFillSpacing(lines.columns);
  const double rowSpacing = dwmFillSpacing(lines.rows);
  const double firstColumn = lines.columns.front(), firstRow = lines.rows.front();
  // Expected spacings for this fill of this output.
  const double stretchX = 144.0 * outputWidth / sourceWidth;
  const double stretchY = 90.0 * outputHeight / sourceHeight;
  const double uniformScale = (std::min)(static_cast<double>(outputWidth) / sourceWidth,
                                         static_cast<double>(outputHeight) / sourceHeight);
  const double fitX = 144.0 * uniformScale, fitY = 90.0 * uniformScale;
  const double coverScale = (std::max)(static_cast<double>(outputWidth) / sourceWidth,
                                       static_cast<double>(outputHeight) / sourceHeight);
  const double coverX = 144.0 * coverScale, coverY = 90.0 * coverScale;
  const auto nearValue = [](double actual, double expected) { return std::abs(actual - expected) <= 3.0; };
  const char* verdict = "inconclusive";
  if (nearValue(columnSpacing, stretchX) && nearValue(rowSpacing, stretchY) && firstColumn <= 3 && firstRow <= 3)
    verdict = "stretched";
  else if (nearValue(columnSpacing, fitX) && nearValue(rowSpacing, fitY) && std::abs(firstColumn - (outputWidth - sourceWidth * uniformScale) / 2.0) <= 3.0)
    verdict = "letterboxed";
  else if (nearValue(columnSpacing, coverX) && nearValue(rowSpacing, coverY))
    verdict = "cropped";
  std::cout << "INFO DWM_FILL result=" << verdict
      << " source=" << sourceWidth << "x" << sourceHeight
      << " destination=" << outputWidth << "x" << outputHeight
      << " columnSpacing=" << columnSpacing
      << " rowSpacing=" << rowSpacing
      << " firstColumn=" << firstColumn
      << " firstRow=" << firstRow
      << " lines=" << lines.columns.size() << "x" << lines.rows.size()
      << " expectedStretch=" << stretchX << "x" << stretchY
      << " expectedLetterbox=" << fitX << "x" << fitY
      << " expectedCover=" << coverX << "x" << coverY
      << std::endl;
  if (std::string(verdict) == "inconclusive") {
    error("dwm fill probe measured a mapping that is neither stretch, letterbox nor cover");
    return false;
  }
  return true;
}

// ------------------------------------------------------- cursor intent probe
// The desktop cannot answer "does the game want a pointer?" because this host's
// own blank keeps GetCursorInfo showing a handle. A fake game window, on its own
// thread, answers WM_SETCURSOR the way a game does: TRUE after setting its own
// shape, FALSE when it wants the default or none. No game, overlay or capture is
// involved; the window is hidden and destroyed.
constexpr wchar_t kCursorProbeGameClass[] = L"ArcPowerCursorProbeGameV1";

struct CursorProbeGame {
  std::atomic<HWND> hwnd{nullptr};
  std::atomic<bool> wantsPointer{true};
  std::atomic<bool> hide{false};
  std::atomic<bool> stalled{false};
  std::atomic<HCURSOR> shape{nullptr};
  std::atomic<unsigned> asked{0};
  std::thread thread;

  static LRESULT CALLBACK proc(HWND window, UINT message, WPARAM wparam, LPARAM lparam) {
    if (message == WM_NCCREATE) SetWindowLongPtrW(window, GWLP_USERDATA,
        reinterpret_cast<LONG_PTR>(reinterpret_cast<CREATESTRUCTW*>(lparam)->lpCreateParams));
    auto* self = reinterpret_cast<CursorProbeGame*>(GetWindowLongPtrW(window, GWLP_USERDATA));
    if (message == WM_SETCURSOR) {
      if (!self) return FALSE;
      ++self->asked;
      if (self->stalled.load()) Sleep(300); // busy past the host's timeout
      if (!self->wantsPointer.load()) return FALSE; // the default or none
      if (self->hide.load()) { SetCursor(nullptr); return TRUE; } // hidden, not a shape
      if (const HCURSOR drawn = self->shape.load()) SetCursor(drawn);
      return TRUE; // the game set its own cursor
    }
    if (message == WM_DESTROY) { PostQuitMessage(0); return 0; }
    return DefWindowProcW(window, message, wparam, lparam);
  }
  bool start() {
    thread = std::thread([this] {
      WNDCLASSEXW wc{sizeof(wc)};
      wc.lpfnWndProc = proc; wc.hInstance = GetModuleHandleW(nullptr); wc.lpszClassName = kCursorProbeGameClass;
      if (!RegisterClassExW(&wc) && GetLastError() != ERROR_CLASS_ALREADY_EXISTS) { PostQuitMessage(0); return; }
      const HWND created = CreateWindowExW(0, kCursorProbeGameClass, L"", WS_POPUP, 0, 0, 1, 1,
          HWND_MESSAGE, nullptr, wc.hInstance, this);
      if (!created) { PostQuitMessage(0); return; }
      hwnd = created;
      MSG message{};
      while (GetMessageW(&message, nullptr, 0, 0) > 0) { TranslateMessage(&message); DispatchMessageW(&message); }
    });
    for (int attempt = 0; attempt < 2000 && !hwnd.load(); ++attempt) Sleep(1);
    return hwnd.load() != nullptr;
  }
  void stop() {
    if (HWND window = hwnd.load()) PostMessageW(window, WM_CLOSE, 0, 0);
    if (thread.joinable()) thread.join();
  }
  ~CursorProbeGame() { stop(); }
};

bool thumbnailCursorProbe() {
  // The host class still needs a fallback shape for DefWindowProc off the
  // region, and double-clicks still matter for buttons.
  const auto arrow = LoadCursorW(nullptr, MAKEINTRESOURCEW(32512));
  const auto wc = ThumbnailAsrRuntime::hostClass();
  if (!wc.hCursor || wc.hCursor != arrow || !(wc.style & CS_DBLCLKS)) return false;
  // The blank is a real cursor handle, never nullptr, and not the arrow.
  const auto blank = thumbnailBlankCursor();
  if (!blank || blank == arrow) return false;
  ICONINFO icon{};
  if (!GetIconInfo(blank, &icon)) return false;
  const bool blankShape = icon.xHotspot == 0 && icon.yHotspot == 0 && icon.hbmMask && icon.hbmColor;
  if (icon.hbmColor) DeleteObject(icon.hbmColor);
  if (icon.hbmMask) DeleteObject(icon.hbmMask);
  // GetCursorInfo reports three states, and only one is a shape. A hidden
  // pointer is evidence (the game called SetCursor(nullptr)); our blank, a
  // suppressed pointer and a null handle are not.
  const HCURSOR shapes[] = {arrow, nullptr, blank};
  const auto hiddenSample = thumbnailCursorSample(0, nullptr, blank);
  const auto blankSample = thumbnailCursorSample(CURSOR_SHOWING, blank, blank);
  const auto nullSample = thumbnailCursorSample(CURSOR_SHOWING, nullptr, blank);
  const auto suppressedSample = thumbnailCursorSample(CURSOR_SUPPRESSED, arrow, blank);
  const auto shapeSample = thumbnailCursorSample(CURSOR_SHOWING, arrow, blank);
  const bool shapeOnly = hiddenSample.kind == ThumbnailShapeKind::Hidden
      && blankSample.kind == ThumbnailShapeKind::Uninformative
      && nullSample.kind == ThumbnailShapeKind::Uninformative
      && suppressedSample.kind == ThumbnailShapeKind::Uninformative
      && shapeSample.kind == ThumbnailShapeKind::Shape && shapeSample.shape == arrow;
  // Every answer/shape pair: the blank is installed only together with the
  // sprite, and only a TRUE answer with a drawable shape produces one.
  bool framesAgree = true;
  for (const bool answered : {true, false})
    for (const bool wants : {true, false})
      for (const HCURSOR shape : shapes) {
        const auto frame = thumbnailCursorFrame({answered, wants}, shape, blank);
        const bool drawable = answered && wants && shape && shape != blank;
        if (frame.sprite != frame.blank || frame.sprite != drawable) framesAgree = false;
        if (thumbnailHostCursor(frame) != (frame.blank ? ThumbnailHostCursor::Blank : ThumbnailHostCursor::Restore))
          framesAgree = false;
      }
  // The forwarding gate reads the block's routing state, never a cursor frame.
  const bool routes = !thumbnailInputClickThrough(ThumbnailInputState::Active);
  const bool forwardGate = thumbnailForwardsInput(routes, WM_MOUSEMOVE)
      && !thumbnailForwardsInput(false, WM_MOUSEMOVE)
      && !thumbnailForwardsInput(true, WM_SETCURSOR) && !thumbnailForwardsInput(true, WM_KEYDOWN);

  CursorProbeGame game;
  if (!game.start()) return false;
  // The fake game calls SetCursor like a real one: put the desktop's cursor back
  // when the probe leaves, whatever it was.
  CURSORINFO saved{sizeof(saved)};
  const bool savedCursor = GetCursorInfo(&saved) != FALSE && saved.flags == CURSOR_SHOWING && saved.hCursor;
  struct RestoreCursor { HCURSOR shape; ~RestoreCursor() { if (shape) SetCursor(shape); } }
      restoreCursor{savedCursor ? saved.hCursor : nullptr};
  ThumbnailCursorAuthority authority;
  const LPARAM detail = MAKELPARAM(HTCLIENT, WM_MOUSEMOVE);
  const auto ask = [&] { return thumbnailAskCursor(game.hwnd.load(), detail); };
  const auto sprite = [&] { return authority.frame(blank).sprite; };

  // TRUE: the game wants a pointer and drew the arrow.
  game.wantsPointer = true;
  game.hide = false;
  game.shape = arrow;
  ThumbnailCursorAnswer answer = ask();
  const bool trueAnswered = answer.answered && answer.wantsPointer;
  authority.observe(answer, shapeSample);
  const auto wanted = authority.frame(blank);
  const bool trueFrame = wanted.sprite && wanted.blank
      && thumbnailHostCursor(wanted) == ThumbnailHostCursor::Blank
      && thumbnailForwardsInput(routes, WM_MOUSEMOVE);

  // FALSE: no sprite and the blank released, but the block is still active, so
  // input is still intercepted and forwarded. Only the drawing changed.
  game.wantsPointer = false;
  game.shape = nullptr;
  answer = ask();
  const bool falseAnswered = answer.answered && !answer.wantsPointer;
  authority.observe(answer, nullSample);
  const auto hidden = authority.frame(blank);
  const bool falseFrame = !hidden.sprite && !hidden.blank
      && thumbnailHostCursor(hidden) == ThumbnailHostCursor::Restore
      && thumbnailForwardsInput(routes, WM_MOUSEMOVE);

  // TRUE again: the sprite returns with the shape the game draws now.
  game.wantsPointer = true;
  game.hide = false;
  game.shape = arrow;
  answer = ask();
  authority.observe(answer, shapeSample);
  const auto restored = authority.frame(blank);
  const bool restoredFrame = restored.sprite && restored.blank
      && thumbnailHostCursor(restored) == ThumbnailHostCursor::Blank
      && thumbnailForwardsInput(routes, WM_MOUSEMOVE);

  // A shape change while TRUE replaces the sprite without a mode transition,
  // and our own 1x1 blank is not a shape: the previous shape survives.
  game.shape = blank;
  answer = ask();
  authority.observe(answer, blankSample);
  const bool blankShapeIgnored = sprite();
  const HCURSOR spinner = static_cast<HCURSOR>(CopyIcon(arrow));
  authority.observe({true, true}, {ThumbnailShapeKind::Shape, spinner});
  const bool shapeChanged = spinner && sprite() && authority.shape() == spinner;
  if (spinner) DestroyCursor(spinner);

  // TRUE + SetCursor(nullptr): the game hides the pointer. Clearing the cached
  // shape is what stops the last sprite (a spinner) from outliving gameplay.
  game.hide = true;
  game.shape = nullptr;
  answer = ask();
  const bool hiddenAnswered = answer.answered && answer.wantsPointer;
  authority.observe(answer, hiddenSample);
  const auto noPointer = authority.frame(blank);
  const bool hiddenFrame = hiddenAnswered && !noPointer.sprite && !noPointer.blank
      && authority.shape() == nullptr
      && thumbnailHostCursor(noPointer) == ThumbnailHostCursor::Restore;
  game.hide = false;

  // A timed-out question is not evidence: the last answer and shape stand.
  game.wantsPointer = true;
  game.shape = arrow;
  answer = ask();
  authority.observe(answer, shapeSample);
  game.stalled = true;
  const auto started = std::chrono::steady_clock::now();
  answer = ask();
  const auto elapsed = std::chrono::duration_cast<std::chrono::milliseconds>(
      std::chrono::steady_clock::now() - started).count();
  authority.observe(answer, {});
  game.stalled = false;
  const bool timeoutBounded = !answer.answered && elapsed < 1000;
  const bool timeoutKept = sprite();
  const bool asked = game.asked.load() >= 6;

  // The ask itself runs on ThumbnailCursorAsker, never on the host thread. A
  // game stalled far past the timeout must not stall a caller reading the
  // published observation, and the newest observation must still arrive later.
  bool askerNonBlocking = false;
  {
    ThumbnailCursorAsker asker;
    if (asker.start(blank)) {
      game.hide = false;
      game.wantsPointer = true;
      game.shape = arrow;
      game.stalled = true;
      asker.setTarget(game.hwnd.load(), detail);
      const auto before = std::chrono::steady_clock::now();
      asker.requestAsk();
      for (int read = 0; read < 32; ++read) (void)asker.latestObservation();
      const auto readElapsed = std::chrono::duration_cast<std::chrono::milliseconds>(
          std::chrono::steady_clock::now() - before).count();
      const bool didNotBlock = readElapsed < 100; // far below the game's 300 ms
      game.stalled = false;
      asker.requestAsk();
      bool observed = false;
      unsigned long long seen = 0;
      const auto deadline = std::chrono::steady_clock::now() + std::chrono::seconds(2);
      while (std::chrono::steady_clock::now() < deadline) {
        const auto observation = asker.latestObservation();
        if (observation.revision != seen && observation.revision != 0) {
          seen = observation.revision;
          if (observation.answer.answered) {
            observed = observation.answer.wantsPointer;
            break;
          }
        }
        Sleep(1);
      }
      // The worker thread must be a different thread, not the caller running
      // the ask inline. Checked after the observation arrived, so the worker
      // has definitely run at least once.
      const bool offThread = asker.workerId() != std::thread::id{}
          && asker.workerId() != std::this_thread::get_id();
      asker.stop();
      askerNonBlocking = didNotBlock && offThread && observed;
    }
  }

  // ---------------------------------------- input routing is a separate decision
  // A FALSE answer must not change what the block does with the mouse. The
  // forwarded event carries the mapped point in the game's client, never the raw
  // overlay position: a game that reads client coordinates from a physical
  // overlay position highlights the wrong row and clicks the wrong target.
  const auto map = probeThumbnailMap();
  const HWND recipient = reinterpret_cast<HWND>(static_cast<uintptr_t>(0x5a5a));
  const auto readBounds = [&](RECT& live) { live = map.source; return true; };
  const auto resolveRecipient = [&](POINT client, POINT& point, bool) {
    point = {map.source.left + client.x, map.source.top + client.y};
    return recipient;
  };
  const POINT overlayPoint{960, 540};
  POINT mappedClient{};
  MouseEvent forwarded{};
  const bool forwardsWhileHidden = !hidden.sprite && thumbnailForwardsInput(routes, WM_MOUSEMOVE)
      && thumbnailMouseEvent(map, overlayPoint, false, game.hwnd.load(), 4242, WM_MOUSEMOVE, 0,
             readBounds, resolveRecipient, forwarded)
      && map.toClient(overlayPoint, mappedClient)
      && forwarded.target == recipient
      && GET_X_LPARAM(forwarded.lparam) == map.source.left + mappedClient.x
      && GET_Y_LPARAM(forwarded.lparam) == map.source.top + mappedClient.y
      && forwarded.lparam != MAKELPARAM(overlayPoint.x, overlayPoint.y);

  // The four inactive states are the only ones that may set the hit-test bit, and
  // none of them is derived from a cursor frame.
  const bool statesEnumerated = thumbnailInputState({true, true, true, true, true}) == ThumbnailInputState::Active
      && thumbnailInputState({true, true, false, true, true}) == ThumbnailInputState::NoTarget
      && thumbnailInputState({true, true, true, false, true}) == ThumbnailInputState::NotForeground
      && thumbnailInputState({true, true, true, true, false}) == ThumbnailInputState::CaptureLost
      && thumbnailInputState({true, false, true, true, true}) == ThumbnailInputState::Stopped
      && thumbnailInputState({false, true, true, true, true}) == ThumbnailInputState::Stopped
      && !thumbnailInputClickThrough(ThumbnailInputState::Active)
      && thumbnailInputClickThrough(ThumbnailInputState::NoTarget)
      && thumbnailInputClickThrough(ThumbnailInputState::Stopped)
      && thumbnailInputClickThrough(ThumbnailInputState::CaptureLost)
      && thumbnailInputClickThrough(ThumbnailInputState::NotForeground);

  // A real host window, styled exactly as makeHost creates it, driven through
  // every state by the same call the runtime uses. The image centre is inside the
  // host's hit region, so a hit test there lands on the host unless the host is
  // click-through.
  RECT region = map.hitRegion();
  const bool insideRegion = PtInRect(&region, overlayPoint) != FALSE;
  bool hostStyle = false;
  WNDCLASSEXW probeHostClass = ThumbnailAsrRuntime::hostClass();
  if (RegisterClassExW(&probeHostClass) || GetLastError() == ERROR_CLASS_ALREADY_EXISTS) {
    const HWND probeHost = CreateWindowExW(ThumbnailAsrRuntime::hostBaseExStyle(), probeHostClass.lpszClassName,
        L"", WS_POPUP, 0, 0, 1, 1, nullptr, nullptr, probeHostClass.hInstance, nullptr);
    if (probeHost) {
      const auto stateHit = [&](ThumbnailInputState state, bool& clickThrough) {
        if (!ThumbnailAsrRuntime::applyInputState(probeHost, state)) return ThumbnailHitTest{false, false};
        const LONG_PTR style = GetWindowLongPtrW(probeHost, GWL_EXSTYLE);
        clickThrough = (style & WS_EX_TRANSPARENT) != 0;
        return thumbnailHitTest(clickThrough, insideRegion);
      };
      // The base style carries no hit-test bit, so an active host can only have
      // one if a state set it.
      const bool baseClear = (ThumbnailAsrRuntime::hostBaseExStyle() & WS_EX_TRANSPARENT) == 0;
      const bool createdClear = baseClear && (GetWindowLongPtrW(probeHost, GWL_EXSTYLE) & WS_EX_TRANSPARENT) == 0;
      bool activeClickThrough{};
      const ThumbnailHitTest active = stateHit(ThumbnailInputState::Active, activeClickThrough);
      bool inactiveSetsBit = true;
      for (const ThumbnailInputState state : {ThumbnailInputState::NoTarget, ThumbnailInputState::Stopped,
              ThumbnailInputState::CaptureLost, ThumbnailInputState::NotForeground}) {
        bool clickThrough{};
        const ThumbnailHitTest hit = stateHit(state, clickThrough);
        if (!clickThrough || hit.host || !hit.below) inactiveSetsBit = false;
      }
      // Active again after a click-through state: no stale bit may survive, and
      // both cursor answers reach this same state.
      bool recoveredClickThrough{};
      const ThumbnailHitTest activeAgain = stateHit(ThumbnailInputState::Active, recoveredClickThrough);
      const bool activeBothAnswers = wanted.sprite && !hidden.sprite && !activeClickThrough
          && active.host && !active.below;
      hostStyle = createdClear && insideRegion && activeBothAnswers
          && inactiveSetsBit && !recoveredClickThrough && activeAgain.host && !activeAgain.below;
      DestroyWindow(probeHost);
    }
  }

  const bool valid = blankShape && shapeOnly && framesAgree && forwardGate && trueAnswered && trueFrame
      && falseAnswered && falseFrame && restoredFrame && blankShapeIgnored && shapeChanged
      && hiddenFrame && timeoutBounded && timeoutKept && asked && askerNonBlocking
      && forwardsWhileHidden && statesEnumerated && hostStyle;
  if (!valid) { error("cursor intent probe failed"); return false; }
  std::cout << "cursor-intent-probe PASS true=answer+shape+sprite+blank answered=" << game.asked.load()
      << " false=no-sprite+blank-released+still-forwarding shape-change=in-place"
      << " hidden=no-sprite+no-blank+cleared-shape"
      << " uninformative=previous-shape-kept"
      << " timeout-kept=" << (timeoutBounded && timeoutKept ? 1 : 0)
      << " asker=off-thread+bounded answer-arrives-after-stall=" << (askerNonBlocking ? 1 : 0)
      << " blank-never-without-sprite=1 forwarded=mapped-client-point"
      << " active=not-click-through click-through=inactive-only states=4" << std::endl;
  return true;
}

bool nativeMouseMappingProbe() {
  const bool passed = mapInputAxis(960, 1280, 1920, 96, 144) == 426
      && mapInputAxis(1919, 1280, 1920, 96, 144) == 852
      && mapInputAxis(960, 1280, 1920, 144, 144) == 640
      && mapInputAxis(0, 1280, 1920, 96, 144) == 0
      && mapInputAxis(1919, 1280, 1920, 96, 0) == 1279
      && mapInputAxis(0, 1280, 0, 96, 144) == 0 && thumbnailMappingProbe()
      && thumbnailFillMappingProbe() && asrFillSettingProbe() && thumbnailStaleGeometryProbe();
  if (!passed) error("DPI-aware mouse mapping probe failed");
  return passed;
}

bool nativeMouseDispatcherProbe() {
  const HWND target = reinterpret_cast<HWND>(static_cast<uintptr_t>(0x1234));
  std::deque<MouseEvent> queue;
  size_t dropped{}, coalesced{};
  ThumbnailGesture gesture;
  const HWND boundGame = reinterpret_cast<HWND>(static_cast<uintptr_t>(0x2000));
  auto send = [&](UINT msg, WPARAM keys, bool wantsDouble = true) {
    MouseEvent edge{target, msg, keys, MAKELPARAM(320, 250), false, boundGame, 4242, true};
    if (!gesture.record(edge, wantsDouble)) return false;
    queue.push_back(edge);
    return true;
  };
  auto emit = [&](MouseEvent edge) { queue.push_back(edge); };
  if (!send(WM_LBUTTONDOWN, MK_LBUTTON) || !send(WM_RBUTTONDOWN, MK_RBUTTON | MK_LBUTTON)) return false;
  // Lost left up outside, already back inside with right held. Neither cursor
  // position nor a second poll may mask or duplicate the original child's up.
  const auto map = probeThumbnailMap();
  POINT client{};
  if (map.toClient({0, 300}, client) || !map.toClient({1200, 300}, client)) return false;
  gesture.reconcile(MK_RBUTTON, emit);
  gesture.reconcile(MK_RBUTTON, emit);
  if (queue.size() != 3 || queue.back().message != WM_LBUTTONUP || queue.back().target != target || queue.back().gameRoot != boundGame ||
      queue.back().lparam != MAKELPARAM(320, 250) || queue.back().wparam != MK_RBUTTON ||
      !gesture.recipient() || send(WM_LBUTTONUP, MK_RBUTTON) || !send(WM_RBUTTONUP, 0) || gesture.recipient()) return false;
  queue.clear();
  for (const auto& b : kButtonMessages) {
    for (UINT msg : {b.down, b.up, b.twice, b.up})
      if (!send(msg, MAKEWPARAM(msg == b.up ? 0 : b.key, b.xbutton))) return false;
    if (queue.size() != 4 || queue[2].message != b.twice || gesture.recipient()
        || !send(b.twice, MAKEWPARAM(b.key, b.xbutton), false) || queue.back().message != b.down) return false;
    gesture.reconcile(0, emit);
    if (queue.back().message != b.up || HIWORD(queue.back().wparam) != b.xbutton) return false;
    queue.clear();
  }
  queue.clear();
  for (UINT msg : {WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEWHEEL}) {
    MouseEvent event{};
    const auto rootAt96Dpi = [&](POINT, POINT& point, bool wheel) {
      if (!wheel) { point.x -= 240; point.y -= 66; }
      return target;
    };
    if (!thumbnailMouseEvent(probeThumbnailMap(), {480, 300}, false, target, 4242, msg,
        msg == WM_LBUTTONDOWN ? MK_LBUTTON : msg == WM_MOUSEWHEEL ? MAKEWPARAM(0, WHEEL_DELTA) : 0,
        [](RECT& live) { live = probeThumbnailMap().source; return true; }, rootAt96Dpi, event)) return false;
    enqueueBoundedMouseMove(queue, event, 2, dropped, coalesced);
  }
  if (queue.size() != 3 || queue[0].message != WM_LBUTTONDOWN || queue[1].message != WM_LBUTTONUP ||
      queue[0].lparam != MAKELPARAM(320, 250) || queue[1].lparam != queue[0].lparam ||
      queue[2].lparam != MAKELPARAM(560, 316) || !queue[0].foregroundOnly) return false;
  queue.clear();
  enqueueBoundedMouseMove(queue, {target, WM_MOUSEMOVE, 0, 1, false}, 2, dropped, coalesced);
  enqueueBoundedMouseMove(queue, {target, WM_MOUSEMOVE, 0, 2, false}, 2, dropped, coalesced);
  if (queue.size() != 1 || queue.front().lparam != 2 || coalesced != 1) {
    error("mouse dispatcher probe failed: adjacent move was not coalesced to latest position");
    return false;
  }

  enqueueBoundedMouseMove(queue, {target, WM_LBUTTONDOWN, MK_LBUTTON, 3, false}, 2, dropped, coalesced);
  enqueueBoundedMouseMove(queue, {target, WM_MOUSEMOVE, MK_LBUTTON, 4, false}, 2, dropped, coalesced);
  enqueueBoundedMouseMove(queue, {target, WM_LBUTTONUP, 0, 5, false}, 2, dropped, coalesced);
  enqueueBoundedMouseMove(queue, {target, WM_MOUSEWHEEL, MAKEWPARAM(0, WHEEL_DELTA), 6, false}, 2, dropped, coalesced);
  enqueueBoundedMouseMove(queue, {target, WM_MOUSEMOVE, 0, 7, false}, 2, dropped, coalesced);
  const std::vector<MouseEvent> transitions = [&] {
    std::vector<MouseEvent> result;
    for (const auto& event : queue)
      if (event.message == WM_LBUTTONDOWN || event.message == WM_LBUTTONUP || event.message == WM_MOUSEWHEEL)
        result.push_back(event);
    return result;
  }();
  const bool transitionsPreserved = transitions.size() == 3
      && transitions[0].message == WM_LBUTTONDOWN && transitions[0].wparam == MK_LBUTTON && transitions[0].lparam == 3
      && transitions[1].message == WM_LBUTTONUP && transitions[1].wparam == 0 && transitions[1].lparam == 5
      && transitions[2].message == WM_MOUSEWHEEL && transitions[2].wparam == MAKEWPARAM(0, WHEEL_DELTA) && transitions[2].lparam == 6;
  const bool bounded = static_cast<size_t>(std::count_if(queue.begin(), queue.end(), [](const MouseEvent& event) {
    return event.message == WM_MOUSEMOVE && !event.releaseAll;
  })) <= 2;
  const bool releasePreserved = [&] {
    std::deque<MouseEvent> releaseQueue{{target, 0, 0, 8, true}};
    enqueueBoundedMouseMove(releaseQueue, {target, WM_MOUSEMOVE, 0, 9, false}, 1, dropped, coalesced);
    return releaseQueue.size() == 2 && releaseQueue.front().releaseAll;
  }();
  const HWND gameRoot = reinterpret_cast<HWND>(static_cast<uintptr_t>(0x2000));
  const HWND childOne = reinterpret_cast<HWND>(static_cast<uintptr_t>(0x2001));
  const HWND childTwo = reinterpret_cast<HWND>(static_cast<uintptr_t>(0x2002));
  const HWND otherRoot = reinterpret_cast<HWND>(static_cast<uintptr_t>(0x3000));
  const HWND otherChild = reinterpret_cast<HWND>(static_cast<uintptr_t>(0x3001));
  constexpr DWORD gamePid = 4242, otherPid = 8484;
  const bool identityValidation = windowIdentityMatches(true, gamePid, gameRoot, gameRoot, gamePid)
      && !windowIdentityMatches(true, 0, gameRoot, gameRoot, gamePid)
      && !windowIdentityMatches(true, gamePid, gameRoot, nullptr, gamePid)
      && !windowIdentityMatches(true, otherPid, gameRoot, gameRoot, gamePid)
      && !windowIdentityMatches(true, gamePid, otherRoot, gameRoot, gamePid)
      && !windowIdentityMatches(false, gamePid, gameRoot, gameRoot, gamePid);
  const SteadyTime sharedDeadline = std::chrono::steady_clock::now() + std::chrono::milliseconds(500);
  const bool sharedDeadlineSelected = selectCleanupDeadline(sharedDeadline - std::chrono::milliseconds(80), true, sharedDeadline) == sharedDeadline
      && selectCleanupDeadline(sharedDeadline - std::chrono::milliseconds(20), true, sharedDeadline) == sharedDeadline
      && selectCleanupDeadline(sharedDeadline - std::chrono::milliseconds(80), false, sharedDeadline) == sharedDeadline - std::chrono::milliseconds(80);
  const std::deque<MouseEvent> queuedRelease{{gameRoot, 0, 0, 0, true, gameRoot, gamePid}};
  const bool releaseDeduped = releaseAlreadyScheduled(queuedRelease, false, nullptr, 0, gameRoot, gamePid)
      && releaseAlreadyScheduled({}, true, gameRoot, gamePid, gameRoot, gamePid)
      && !releaseAlreadyScheduled({}, false, nullptr, 0, gameRoot, gamePid);
  std::deque<MouseEvent> treeQueue{
      {childOne, WM_MOUSEMOVE, 0, 10, false, gameRoot, gamePid},
      {childOne, WM_LBUTTONDOWN, MK_LBUTTON, 11, false, gameRoot, gamePid},
      {otherChild, WM_MOUSEWHEEL, 12, 13, false, otherRoot, otherPid},
      {gameRoot, 0, 0, 14, true, gameRoot, gamePid},
      {childTwo, WM_RBUTTONUP, 0, 15, false, gameRoot, gamePid}};
  eraseQueuedGameEvents(treeQueue, gameRoot, gamePid);
  const bool gameEventsCleared = treeQueue.size() == 2 && treeQueue[0].target == otherChild
      && treeQueue[1].releaseAll && treeQueue[1].gameRoot == gameRoot && treeQueue[1].processId == gamePid;
  const std::unordered_map<HWND, HeldButtonsState> held{
      {childOne, {gameRoot, gamePid, kLeft | kX1, 111}},
      {childTwo, {gameRoot, gamePid, kRight, 222}},
      {otherChild, {otherRoot, otherPid, kMiddle, 333}}};
  const auto releaseTargets = heldTargetsForGame(held, gameRoot, gamePid);
  const bool allChildrenReleased = releaseTargets.size() == 2
      && std::find(releaseTargets.begin(), releaseTargets.end(), childOne) != releaseTargets.end()
      && std::find(releaseTargets.begin(), releaseTargets.end(), childTwo) != releaseTargets.end();
  const bool perTargetReleaseCoordinates = heldClientPointForTarget(held, childOne, gameRoot, gamePid) == 111
      && heldClientPointForTarget(held, childTwo, gameRoot, gamePid) == 222
      && heldClientPointForTarget(held, otherChild, gameRoot, gamePid) == 0;
  std::vector<std::pair<HWND, DWORD>> knownGames{{gameRoot, gamePid}, {otherRoot, otherPid}};
  forgetGameWithoutHeldButtons(knownGames, held, gameRoot, gamePid);
  const bool retainedUntilReleased = knownGames.size() == 2;
  forgetGameWithoutHeldButtons(knownGames, {}, gameRoot, gamePid);
  const bool prunedAfterRelease = knownGames.size() == 1 && knownGames.front() == std::make_pair(otherRoot, otherPid);
  if (dropped != 1 || !transitionsPreserved || !bounded || !releasePreserved
      || !gameEventsCleared || !allChildrenReleased || !retainedUntilReleased || !prunedAfterRelease
      || !identityValidation || !sharedDeadlineSelected || !releaseDeduped || !perTargetReleaseCoordinates) {
    error("mouse dispatcher probe failed: bounded backlog changed a button/wheel/release event");
    return false;
  }
  std::cout << "Mouse dispatcher probe passed: (480,300) -> button client (320,250), wheel screen (560,316); bounded moves; transition order; tree clear; multi-child release coordinates; identity/deadline safety.\n";
  return true;
}

bool fsrShaderCompileProbe() {
  wchar_t modulePath[MAX_PATH * 4]{};
  const DWORD moduleLength = GetModuleFileNameW(nullptr, modulePath, static_cast<DWORD>(std::size(modulePath)));
  if (!moduleLength || moduleLength >= std::size(modulePath)) {
    error("FSR shader probe could not resolve its executable path");
    return false;
  }
  std::wstring fsrPath(modulePath, moduleLength);
  const size_t separator = fsrPath.find_last_of(L"\\/");
  if (separator == std::wstring::npos) { error("FSR shader probe could not resolve its executable directory"); return false; }
  fsrPath.resize(separator + 1);
  fsrPath += L"fsr1\\ArcPower.Fsr1.hlsl";
  const UINT flags = D3DCOMPILE_OPTIMIZATION_LEVEL3 | D3DCOMPILE_ENABLE_STRICTNESS;
  const auto compile = [&](const char* entry, const char* profile) {
    ComPtr<ID3DBlob> shader, diagnostics;
    const HRESULT hr = D3DCompileFromFile(fsrPath.c_str(), nullptr, D3D_COMPILE_STANDARD_FILE_INCLUDE,
        entry, profile, flags, 0, &shader, &diagnostics);
    if (SUCCEEDED(hr)) return true;
    std::string detail;
    if (diagnostics && diagnostics->GetBufferPointer() && diagnostics->GetBufferSize()) {
      detail.assign(static_cast<const char*>(diagnostics->GetBufferPointer()), diagnostics->GetBufferSize());
    }
    error("FSR shader probe failed for " + std::string(entry) + (detail.empty() ? "" : ": " + detail));
    return false;
  };
  return compile("VS", "vs_5_0") && compile("EasuPS", "ps_5_0") && compile("RcasPS", "ps_5_0");
}

void readCommands() {
  std::string line;
  while (std::getline(std::cin, line)) {
    std::istringstream input(line);
    std::string verb, extra;
    input >> verb;
    if (verb == "STOP" && parseStopCommand(line)) { g_stop.store(true); return; }
    if (verb == "SET") {
      unsigned long long pid = 0;
      int percent = -1;
      if ((input >> pid >> percent) && !(input >> extra) && pid <= MAXDWORD && (pid > 0 || percent == 0) && percent >= 0 && percent <= 100) {
        std::lock_guard<std::mutex> lock(g_commandMutex);
        g_command.pid = static_cast<DWORD>(pid);
        g_command.percent = percent;
      g_command.asr = false;
      g_command.scale = false;
        g_command.expectedCreation = 0;
        ++g_command.revision;
      } else warning("ignored malformed command; expected SET <decimal-pid> <0-100> or STOP");
      continue;
    }
    if (verb == "ASR") {
      DWORD pid{}; unsigned long long creation{};
      if (parseAsrCommand(line, pid, creation)) {
        std::lock_guard<std::mutex> lock(g_commandMutex);
        g_command.pid = pid;
        g_command.percent = 0;
      g_command.asr = pid != 0;
      g_command.scale = false;
        g_command.expectedCreation = creation;
        ++g_command.revision;
      } else warning("ignored malformed command; expected ASR 0, ASR <decimal-pid> <creation-filetime>, or STOP");
      continue;
    }
    if (verb == "SCALE") {
      DWORD pid{}; unsigned long long creation{}; bool upscale{}; int percent{};
      if (parseScaleCommand(line, pid, creation, upscale, percent)) {
        std::lock_guard<std::mutex> lock(g_commandMutex);
        g_command.pid = pid;
        g_command.percent = percent;
        g_command.asr = upscale;
        g_command.scale = pid != 0;
        g_command.expectedCreation = creation;
        ++g_command.revision;
      } else warning("ignored malformed command; expected SCALE <pid> <creation-filetime> <upscale-0-or-1> <sharpness-0-100>, or SCALE 0 0 0 0");
      continue;
    }
    warning("ignored malformed command; expected SET <decimal-pid> <0-100>, ASR <decimal-pid>, SCALE <pid> <creation-filetime> <upscale> <sharpness>, or STOP");
  }
  g_stop.store(true);
}

Command currentCommand() {
  std::lock_guard<std::mutex> lock(g_commandMutex);
  return g_command;
}

void pumpMessages() {
  MSG message{};
  while (PeekMessageW(&message, nullptr, 0, 0, PM_REMOVE)) {
    TranslateMessage(&message);
    DispatchMessageW(&message);
  }
}

void waitForMessages(DWORD timeoutMs) {
  MsgWaitForMultipleObjects(0, nullptr, FALSE, (std::min<DWORD>)(timeoutMs, 2), QS_ALLINPUT);
}

void messageAwareDelay(DWORD durationMs) {
  const auto deadline = std::chrono::steady_clock::now() + std::chrono::milliseconds(durationMs);
  while (!g_stop.load() && std::chrono::steady_clock::now() < deadline) {
    waitForMessages(2);
    pumpMessages();
  }
}

bool rectEqual(const RECT& a, const RECT& b) {
  return a.left == b.left && a.top == b.top && a.right == b.right && a.bottom == b.bottom;
}

struct Runtime {
  ComPtr<ID3D11Device> device;
  ComPtr<ID3D11DeviceContext> context;
  ComPtr<ID3D11VertexShader> vertexShader;
  ComPtr<ID3D11PixelShader> pixelShader;
  ComPtr<ID3D11PixelShader> lanczosPixelShader;
  ComPtr<ID3D11PixelShader> easuPixelShader;
  ComPtr<ID3D11PixelShader> rcasPixelShader;
  ComPtr<ID3D11Buffer> constants;
  ComPtr<ID3D11SamplerState> sampler;
  ComPtr<ID3D11RasterizerState> rasterizer;
  ComPtr<IDXGIAdapter1> adapter;
  ComPtr<IDXGIOutput> output;
  ComPtr<IDXGIOutputDuplication> duplication;
  RECT outputBounds{};
  DXGI_MODE_ROTATION outputRotation{DXGI_MODE_ROTATION_UNSPECIFIED};
  HWND overlay{};
  bool overlayVisible{};
  ComPtr<IDXGISwapChain> swapChain;
  ComPtr<IDCompositionDevice> compositionDevice;
  ComPtr<IDCompositionTarget> compositionTarget;
  ComPtr<IDCompositionVisual> compositionVisual;
  HANDLE frameLatencyHandle{};
  bool frameAdmitted{};
  bool captureStatsEnabled{};
  unsigned long long captureRenders{}, capturePresents{}, captureBusy{}, captureRetries{};
  // DDA cadence probe (ARC_POWER_DDA_CADENCE=1). Inert unless explicitly
  // enabled; records how often the desktop route acquires and how much wall
  // time it spends waiting, so a future 10-16 ms cadence can be judged from a
  // live run without changing the cadence here.
  bool ddaCadenceEnabled{};
  unsigned long long ddaAcquires{}, ddaFrames{}, ddaTimeouts{}, ddaIdleWaits{};
  long long ddaCadenceStartQpc{};
  long long ddaAcquireTicks{}, ddaIdleWaitTicks{}, ddaPresentTicks{};
  void noteDdaAcquire(long long before, long long after, HRESULT hr) {
    if (!ddaCadenceEnabled) return;
    if (ddaCadenceStartQpc == 0) ddaCadenceStartQpc = before;
    ++ddaAcquires;
    ddaAcquireTicks += after - before;
    if (hr == DXGI_ERROR_WAIT_TIMEOUT) ++ddaTimeouts;
    else if (SUCCEEDED(hr)) ++ddaFrames;
  }
  void noteDdaIdleWait(long long before, long long after) {
    if (!ddaCadenceEnabled) return;
    ++ddaIdleWaits;
    ddaIdleWaitTicks += after - before;
  }
  void reportDdaCadence() {
    if (!ddaCadenceEnabled || ddaCadenceStartQpc == 0) return;
    const double elapsedMs = qpcMs(qpc() - ddaCadenceStartQpc);
    const double acquireMs = qpcMs(ddaAcquireTicks);
    const double idleMs = qpcMs(ddaIdleWaitTicks);
    const double presentMs = qpcMs(ddaPresentTicks);
    const double blockedMs = idleMs + presentMs;
    statusLine("INFO DDA_CADENCE seconds=" + formatFixed(elapsedMs / 1000.0, 3)
        + " acquires=" + std::to_string(ddaAcquires)
        + " frames=" + std::to_string(ddaFrames)
        + " timeouts=" + std::to_string(ddaTimeouts)
        + " acquisitionsPerSecond=" + formatFixed(elapsedMs > 0 ? static_cast<double>(ddaFrames) * 1000.0 / elapsedMs : 0.0, 2)
        + " acquireCallMs=" + formatFixed(acquireMs, 1)
        + " idleWaitMs=" + formatFixed(idleMs, 1)
        + " idleWaits=" + std::to_string(ddaIdleWaits)
        + " presentBlockMs=" + formatFixed(presentMs, 1)
        + " blockedMs=" + formatFixed(blockedMs, 1)
        + " blockedPercent=" + formatFixed(elapsedMs > 0 ? blockedMs * 100.0 / elapsedMs : 0.0, 1));
    ddaCadenceStartQpc = 0;
    ddaAcquires = ddaFrames = ddaTimeouts = ddaIdleWaits = 0;
    ddaAcquireTicks = ddaIdleWaitTicks = ddaPresentTicks = 0;
  }
  // Presenter probe state (--probe-presenter). Every default keeps the probe
  // counters inert on the product path.
  bool probeActive{};
  bool probeNoPresent{};
  bool probeAffinityEnabled{true};
  bool probeSuppressShow{};
  double probePresentedFps{};

  // Presenter selection: auto by default, resolved once per overlay creation.
  PresenterPreference presenterPreference{g_presenterPreference};
  PresenterPath presenterPath{PresenterPath::Legacy};
  // Capture selection for this overlay, set by the route that feeds it.
  CaptureDecision captureDecision{};
  ComPtr<IDXGISwapChain3> flipSwapChain;
  // Flip model rotates back buffers. DX11 exposes the current one through
  // GetBuffer(); this Intel driver keeps the index at 0 and rejects index > 0
  // with DXGI_ERROR_INVALID_CALL, so targets are cached by buffer identity and
  // rebuilt when the exposed buffer changes.
  struct FlipTarget {
    ID3D11Texture2D* texture{};
    ComPtr<ID3D11RenderTargetView> rtv;
    UINT index{};
  };
  std::vector<FlipTarget> flipTargets;
  HWND lastTarget{};
  RECT lastBounds{};
  bool lastAsr{};
  bool lastPaced{};
  unsigned presenterDeviceLostAttempts{};
  unsigned long long presenterPresents{};
  long long presenterStartQpc{};
  // Verified latency and waitable state of the legacy WGC swap chain, read back
  // from DXGI when the presenter was created. Reported in INFO PRESENTER.
  int presenterLatency{};
  bool presenterWaitable{};
  PresentPacing presentPacing;
  // True once a frame has been rendered into the current overlay's back buffer,
  // so a display-cadence tick can re-present that image instead of a blank one.
  // The legacy WGC chain is FLIP_SEQUENTIAL, which preserves buffer contents
  // across Present; a stale-looking duplicate is therefore impossible.
  bool hasRenderedContent{};

  bool flipPresenter() const { return presenterPath == PresenterPath::Flip; }
  // Display cadence applies to the legacy composition presenter on the WGC path
  // only: that is the one chain with a verified waitable frame-latency gate.
  // The DDA chain and the flip presenter keep their source-paced behaviour.
  bool displayCadence() const {
    return g_presentCadence == PresentCadence::Display && !flipPresenter() && presenterWaitable;
  }
  struct CaptureTiming { double sourceGap{}, age{}, renderCpu{}; };
  std::vector<CaptureTiming> captureTimings;
  std::vector<double> captureSubmissionGaps;
  long long lastCaptureTimestamp{}, lastSubmissionQpc{};
  static long long qpc() { LARGE_INTEGER value{}; QueryPerformanceCounter(&value); return value.QuadPart; }
  static double qpcMs(long long ticks) {
    static const double frequency = [] { LARGE_INTEGER value{}; QueryPerformanceFrequency(&value); return static_cast<double>(value.QuadPart); }();
    return static_cast<double>(ticks) * 1000.0 / frequency;
  }
  void recordCaptureTiming(long long timestamp, long long before, long long after) {
    if (!captureStatsEnabled) return;
    // Diagnostic only. Bound memory and print only after scaling has stopped.
    if (captureTimings.size() < 4096) {
      captureTimings.push_back({lastCaptureTimestamp ? (timestamp - lastCaptureTimestamp) / 10000.0 : 0,
          timestamp > 0 ? qpcMs(before) - timestamp / 10000.0 : -1,
          qpcMs(after - before)});
    }
    lastCaptureTimestamp = timestamp;
  }
  void reportCaptureTimings() {
    if (captureTimings.empty()) return;
    const auto reportValues = [&](const char* name, std::vector<double> values) {
      if (values.empty()) return;
      std::sort(values.begin(), values.end());
      const auto percentile = [&](double p) { return values[static_cast<size_t>((values.size() - 1) * p)]; };
      statusLine(std::string("INFO CAPTURE_TIMING metric=") + name + " count=" + std::to_string(values.size())
          + " medianMs=" + std::to_string(percentile(0.50)) + " p95Ms=" + std::to_string(percentile(0.95))
          + " p99Ms=" + std::to_string(percentile(0.99)) + " maxMs=" + std::to_string(values.back()));
    };
    const auto report = [&](const char* name, double CaptureTiming::* field) {
      std::vector<double> values; values.reserve(captureTimings.size());
      for (const auto& sample : captureTimings) if (sample.*field > 0) values.push_back(sample.*field);
      const auto excluded = captureTimings.size() - values.size();
      reportValues(name, std::move(values));
      if (excluded) statusLine(std::string("INFO CAPTURE_TIMING_EXCLUDED metric=") + name
          + " nonpositiveOrUnavailable=" + std::to_string(excluded));
    };
    report("selectedSourceTimestampGap", &CaptureTiming::sourceGap);
    report("captureAgeAtRender", &CaptureTiming::age);
    report("renderAndPresentCpu", &CaptureTiming::renderCpu);
    reportValues("acceptedSubmissionGap", captureSubmissionGaps);
    statusLine("INFO CAPTURE_TIMING_LIMIT capacity=4096 renderSamples=" + std::to_string(captureTimings.size())
        + " renderSamplesOmitted=" + std::to_string(captureRenders > captureTimings.size() ? captureRenders - captureTimings.size() : 0)
        + " submissionGaps=" + std::to_string(captureSubmissionGaps.size()));
  }
  ComPtr<ID3D11RenderTargetView> backBufferRtv;
  ComPtr<ID3D11Texture2D> cropTexture;
  ComPtr<ID3D11ShaderResourceView> cropSrv;
  ComPtr<ID3D11Texture2D> horizontalTexture;
  ComPtr<ID3D11ShaderResourceView> horizontalSrv;
  ComPtr<ID3D11RenderTargetView> horizontalRtv;
  ComPtr<ID3D11Texture2D> scaledTexture;
  ComPtr<ID3D11ShaderResourceView> scaledSrv;
  ComPtr<ID3D11RenderTargetView> scaledRtv;
  ComPtr<ID3D11SamplerState> fsrSampler;
  ComPtr<ID3D11Texture2D> rcasTexture;
  ComPtr<ID3D11ShaderResourceView> rcasSrv;
  ComPtr<ID3D11RenderTargetView> rcasRtv;
  DXGI_FORMAT cropFormat{DXGI_FORMAT_UNKNOWN};
  UINT width{};
  UINT height{};
  RECT viewport{};
  UINT sourceWidth{};
  UINT sourceHeight{};
  RECT sourceBounds{};
  bool hasSourceBounds{};
  bool sourceRefreshPending{};
  bool presentationPending{};
  bool asrMode{};
  RECT hitRegion{};
  bool hitRegionApplied{};

  void initializeDevice(HWND target, bool duplicateDesktop = true) {
    ComPtr<IDXGIFactory1> factory;
    HRESULT hr = CreateDXGIFactory1(IID_PPV_ARGS(&factory));
    if (FAILED(hr)) throw hresult_error(hr, L"CreateDXGIFactory1 failed");
    const HMONITOR targetMonitor = MonitorFromWindow(target, MONITOR_DEFAULTTONEAREST);
    bool matchingOutputFound = false;
    HRESULT deviceCreationError = S_OK;
    for (UINT index = 0; ; ++index) {
      ComPtr<IDXGIAdapter1> candidate;
      hr = factory->EnumAdapters1(index, &candidate);
      if (hr == DXGI_ERROR_NOT_FOUND) break;
      if (FAILED(hr)) throw hresult_error(hr, L"EnumAdapters1 failed");
      DXGI_ADAPTER_DESC1 desc{};
      candidate->GetDesc1(&desc);
      ComPtr<IDXGIOutput> matchedOutput;
      for (UINT outputIndex = 0; ; ++outputIndex) {
        ComPtr<IDXGIOutput> candidateOutput;
        HRESULT outputHr = candidate->EnumOutputs(outputIndex, &candidateOutput);
        if (outputHr == DXGI_ERROR_NOT_FOUND) break;
        if (FAILED(outputHr)) throw hresult_error(outputHr, L"Enumerate adapter outputs failed");
        DXGI_OUTPUT_DESC outputDesc{};
        if (SUCCEEDED(candidateOutput->GetDesc(&outputDesc))
            && outputDesc.AttachedToDesktop && outputDesc.Monitor == targetMonitor) {
          matchedOutput = candidateOutput;
          outputBounds = outputDesc.DesktopCoordinates;
          outputRotation = outputDesc.Rotation;
          matchingOutputFound = true;
          break;
        }
      }
      if (!matchedOutput) continue;
      D3D_FEATURE_LEVEL feature{};
      hr = D3D11CreateDevice(candidate.Get(), D3D_DRIVER_TYPE_UNKNOWN, nullptr,
          D3D11_CREATE_DEVICE_BGRA_SUPPORT, nullptr, 0, D3D11_SDK_VERSION,
          &device, &feature, &context);
      if (SUCCEEDED(hr)) { adapter = candidate; output = matchedOutput; break; }
      deviceCreationError = hr;
      device.Reset(); context.Reset();
    }
    if (!device || !adapter || !output) {
      if (!matchingOutputFound) throw hresult_error(E_NOINTERFACE, L"No attached DXGI output matches the foreground window monitor");
      throw hresult_error(FAILED(deviceCreationError) ? deviceCreationError : E_FAIL,
          L"The adapter owning the foreground monitor output could not create a D3D11 device");
    }
    ComPtr<IDXGIDevice1> latencyDevice;
    if (duplicateDesktop && SUCCEEDED(device.As(&latencyDevice))) {
      const HRESULT latencyHr = latencyDevice->SetMaximumFrameLatency(1);
      if (FAILED(latencyHr)) warning("SetMaximumFrameLatency(1) failed (HRESULT " + std::to_string(static_cast<unsigned long>(latencyHr)) + ")");
    }
    if (duplicateDesktop) {
      ComPtr<IDXGIOutput1> output1;
      if (FAILED(hr = output.As(&output1))) throw hresult_error(hr, L"Query IDXGIOutput1 failed");
      if (FAILED(hr = output1->DuplicateOutput(device.Get(), &duplication)))
        throw hresult_error(hr, L"Create Desktop Duplication for the output failed");
    }
    DXGI_ADAPTER_DESC1 selectedAdapter{};
    DXGI_OUTPUT_DESC selectedOutput{};
    if (FAILED(hr = adapter->GetDesc1(&selectedAdapter))) throw hresult_error(hr, L"Read selected Intel adapter identity failed");
    if (FAILED(hr = output->GetDesc(&selectedOutput))) throw hresult_error(hr, L"Read selected Intel output identity failed");
    std::string outputName;
    for (const wchar_t character : selectedOutput.DeviceName) {
      if (character == L'\0') break;
      outputName.push_back(character >= 0 && character <= 0x7f ? static_cast<char>(character) : '?');
    }
    std::ostringstream outputInfo;
    outputInfo << "INFO Window capture render adapter=0x" << std::hex << selectedAdapter.VendorId << ":0x" << selectedAdapter.DeviceId
      << " output=" << outputName
      << " monitor=0x" << std::uppercase << reinterpret_cast<uintptr_t>(selectedOutput.Monitor);
    statusLine(outputInfo.str());

    ComPtr<ID3DBlob> vs, ps, resizePs, errors;
    hr = D3DCompile(kShader, sizeof(kShader)-1, "ArcPowerScreenSharpen", nullptr, nullptr,
        "VS", "vs_4_0", D3DCOMPILE_OPTIMIZATION_LEVEL3, 0, &vs, &errors);
    if (FAILED(hr)) throw hresult_error(hr, L"Compile vertex shader failed");
    hr = D3DCompile(kShader, sizeof(kShader)-1, "ArcPowerScreenSharpen", nullptr, nullptr,
        "PS", "ps_4_0", D3DCOMPILE_OPTIMIZATION_LEVEL3, 0, &ps, &errors);
    if (FAILED(hr)) throw hresult_error(hr, L"Compile pixel shader failed");
    hr = D3DCompile(kLanczosShader, sizeof(kLanczosShader)-1, "ArcPowerASR", nullptr, nullptr,
        "ResizePS", "ps_4_0", D3DCOMPILE_OPTIMIZATION_LEVEL3, 0, &resizePs, &errors);
    if (FAILED(hr)) throw hresult_error(hr, L"Compile Lanczos-3 pixel shader failed");
    if (FAILED(hr = device->CreateVertexShader(vs->GetBufferPointer(), vs->GetBufferSize(), nullptr, &vertexShader)))
      throw hresult_error(hr, L"CreateVertexShader failed");
    if (FAILED(hr = device->CreatePixelShader(ps->GetBufferPointer(), ps->GetBufferSize(), nullptr, &pixelShader)))
      throw hresult_error(hr, L"CreatePixelShader failed");
    if (FAILED(hr = device->CreatePixelShader(resizePs->GetBufferPointer(), resizePs->GetBufferSize(), nullptr, &lanczosPixelShader)))
      throw hresult_error(hr, L"Create Lanczos-3 pixel shader failed");

    wchar_t modulePath[MAX_PATH * 4]{};
    const DWORD moduleLength = GetModuleFileNameW(nullptr, modulePath, static_cast<DWORD>(std::size(modulePath)));
    if (!moduleLength || moduleLength >= std::size(modulePath)) throw hresult_error(HRESULT_FROM_WIN32(GetLastError()), L"Resolve FSR shader location failed");
    std::wstring fsrPath(modulePath, moduleLength);
    const size_t separator = fsrPath.find_last_of(L"\\/");
    if (separator == std::wstring::npos) throw hresult_error(E_INVALIDARG, L"Resolve FSR shader directory failed");
    fsrPath.resize(separator + 1);
    fsrPath += L"fsr1\\ArcPower.Fsr1.hlsl";
    ComPtr<ID3DBlob> fsrVs, easuPs, rcasPs;
    const UINT shaderFlags = D3DCOMPILE_OPTIMIZATION_LEVEL3 | D3DCOMPILE_ENABLE_STRICTNESS;
    hr = D3DCompileFromFile(fsrPath.c_str(), nullptr, D3D_COMPILE_STANDARD_FILE_INCLUDE, "VS", "vs_5_0", shaderFlags, 0, &fsrVs, &errors);
    if (FAILED(hr)) throw hresult_error(hr, L"Compile FSR vertex shader failed");
    hr = D3DCompileFromFile(fsrPath.c_str(), nullptr, D3D_COMPILE_STANDARD_FILE_INCLUDE, "EasuPS", "ps_5_0", shaderFlags, 0, &easuPs, &errors);
    if (FAILED(hr)) throw hresult_error(hr, L"Compile FSR EASU shader failed");
    hr = D3DCompileFromFile(fsrPath.c_str(), nullptr, D3D_COMPILE_STANDARD_FILE_INCLUDE, "RcasPS", "ps_5_0", shaderFlags, 0, &rcasPs, &errors);
    if (FAILED(hr)) throw hresult_error(hr, L"Compile FSR RCAS shader failed");
    if (FAILED(hr = device->CreateVertexShader(fsrVs->GetBufferPointer(), fsrVs->GetBufferSize(), nullptr, &vertexShader)))
      throw hresult_error(hr, L"Create FSR vertex shader failed");
    if (FAILED(hr = device->CreatePixelShader(easuPs->GetBufferPointer(), easuPs->GetBufferSize(), nullptr, &easuPixelShader)))
      throw hresult_error(hr, L"Create FSR EASU pixel shader failed");
    if (FAILED(hr = device->CreatePixelShader(rcasPs->GetBufferPointer(), rcasPs->GetBufferSize(), nullptr, &rcasPixelShader)))
      throw hresult_error(hr, L"Create FSR RCAS pixel shader failed");
    D3D11_BUFFER_DESC cb{}; cb.ByteWidth = 96; cb.Usage = D3D11_USAGE_DEFAULT; cb.BindFlags = D3D11_BIND_CONSTANT_BUFFER;
    if (FAILED(hr = device->CreateBuffer(&cb, nullptr, &constants))) throw hresult_error(hr, L"CreateBuffer failed");
    D3D11_SAMPLER_DESC sm{}; sm.Filter = D3D11_FILTER_MIN_MAG_MIP_POINT;
    sm.AddressU = sm.AddressV = sm.AddressW = D3D11_TEXTURE_ADDRESS_CLAMP;
    if (FAILED(hr = device->CreateSamplerState(&sm, &sampler))) throw hresult_error(hr, L"CreateSamplerState failed");
    sm.Filter = D3D11_FILTER_MIN_MAG_MIP_LINEAR;
    if (FAILED(hr = device->CreateSamplerState(&sm, &fsrSampler))) throw hresult_error(hr, L"Create FSR sampler failed");
    D3D11_RASTERIZER_DESC rs{}; rs.FillMode = D3D11_FILL_SOLID; rs.CullMode = D3D11_CULL_NONE; rs.DepthClipEnable = TRUE;
    if (FAILED(hr = device->CreateRasterizerState(&rs, &rasterizer))) throw hresult_error(hr, L"CreateRasterizerState failed");
  }

  void resetGraphics() noexcept {
    // Dropping the device/back buffer discards any admitted frame that was not
    // presented. Count it before the state that proves it is gone.
    discardPendingFrame();
    cropSrv.Reset(); cropTexture.Reset(); cropFormat = DXGI_FORMAT_UNKNOWN; backBufferRtv.Reset();
    duplication.Reset(); output.Reset(); adapter.Reset();
    horizontalSrv.Reset(); horizontalRtv.Reset(); horizontalTexture.Reset(); scaledSrv.Reset(); scaledRtv.Reset(); scaledTexture.Reset();
    rcasSrv.Reset(); rcasRtv.Reset(); rcasTexture.Reset();
    fsrSampler.Reset(); sampler.Reset(); rasterizer.Reset(); constants.Reset(); rcasPixelShader.Reset(); easuPixelShader.Reset(); lanczosPixelShader.Reset(); pixelShader.Reset(); vertexShader.Reset();
    context.Reset(); device.Reset(); outputBounds = {}; outputRotation = DXGI_MODE_ROTATION_UNSPECIFIED;
    sourceBounds = {}; hasSourceBounds = false;
    sourceRefreshPending = presentationPending = false;
    hasRenderedContent = false;
  }

  bool updateSourceGeometry(const RECT& bounds) {
    if (hasSourceBounds && rectEqual(sourceBounds, bounds)) return false;
    sourceBounds = bounds; hasSourceBounds = true;
    sourceRefreshPending = true;
    presentationPending = false;
    cropSrv.Reset(); cropTexture.Reset(); cropFormat = DXGI_FORMAT_UNKNOWN;
    sourceWidth = sourceHeight = 0;
    horizontalSrv.Reset(); horizontalRtv.Reset(); horizontalTexture.Reset();
    scaledSrv.Reset(); scaledRtv.Reset(); scaledTexture.Reset(); rcasSrv.Reset(); rcasRtv.Reset(); rcasTexture.Reset();
    return true;
  }

  void copyCapturedWindowFrame(ID3D11Texture2D* frame, UINT sourceX, UINT sourceY, UINT frameWidth, UINT frameHeight) {
    if (!device || !frame || !frameWidth || !frameHeight) throw hresult_error(E_INVALIDARG, L"Invalid captured window frame");
    D3D11_TEXTURE2D_DESC sourceDesc{}; frame->GetDesc(&sourceDesc);
    if (sourceDesc.Format != DXGI_FORMAT_B8G8R8A8_UNORM || sourceX > sourceDesc.Width || sourceY > sourceDesc.Height
        || frameWidth > sourceDesc.Width - sourceX || frameHeight > sourceDesc.Height - sourceY)
      throw hresult_error(E_INVALIDARG, L"Captured window format or dimensions are unsupported");
    if (!cropTexture || sourceWidth != frameWidth || sourceHeight != frameHeight || cropFormat != sourceDesc.Format) {
      cropSrv.Reset(); cropTexture.Reset();
      D3D11_TEXTURE2D_DESC desc{}; desc.Width = frameWidth; desc.Height = frameHeight;
      desc.MipLevels = 1; desc.ArraySize = 1; desc.Format = sourceDesc.Format;
      desc.SampleDesc.Count = 1; desc.Usage = D3D11_USAGE_DEFAULT; desc.BindFlags = D3D11_BIND_SHADER_RESOURCE;
      HRESULT hr = device->CreateTexture2D(&desc, nullptr, &cropTexture);
      if (FAILED(hr)) throw hresult_error(hr, L"Create captured window texture failed");
      D3D11_SHADER_RESOURCE_VIEW_DESC view{}; view.Format = sourceDesc.Format;
      view.ViewDimension = D3D11_SRV_DIMENSION_TEXTURE2D; view.Texture2D.MipLevels = 1;
      if (FAILED(hr = device->CreateShaderResourceView(cropTexture.Get(), &view, &cropSrv)))
        throw hresult_error(hr, L"Create captured window shader resource failed");
      sourceWidth = frameWidth; sourceHeight = frameHeight; cropFormat = sourceDesc.Format;
    }
    D3D11_BOX box{sourceX, sourceY, 0, sourceX + frameWidth, sourceY + frameHeight, 1};
    context->CopySubresourceRegion(cropTexture.Get(), 0, 0, 0, 0, frame, 0, &box);
  }

  void ensureFsrTarget(ComPtr<ID3D11Texture2D>& texture, ComPtr<ID3D11ShaderResourceView>& srv,
      ComPtr<ID3D11RenderTargetView>& rtv, UINT targetWidth, UINT targetHeight) {
    D3D11_TEXTURE2D_DESC current{};
    if (texture) texture->GetDesc(&current);
    if (texture && current.Width == targetWidth && current.Height == targetHeight && current.Format == DXGI_FORMAT_B8G8R8A8_UNORM) return;
    srv.Reset(); rtv.Reset(); texture.Reset();
    D3D11_TEXTURE2D_DESC desc{}; desc.Width = targetWidth; desc.Height = targetHeight;
    desc.MipLevels = 1; desc.ArraySize = 1; desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
    desc.SampleDesc.Count = 1; desc.Usage = D3D11_USAGE_DEFAULT;
    desc.BindFlags = D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET;
    HRESULT hr = device->CreateTexture2D(&desc, nullptr, &texture);
    if (FAILED(hr)) throw hresult_error(hr, L"Create FSR intermediate texture failed");
    if (FAILED(hr = device->CreateShaderResourceView(texture.Get(), nullptr, &srv)))
      throw hresult_error(hr, L"Create FSR intermediate shader resource failed");
    if (FAILED(hr = device->CreateRenderTargetView(texture.Get(), nullptr, &rtv)))
      throw hresult_error(hr, L"Create FSR intermediate render target failed");
  }

  // WGC entry point: stage the captured window surface into cropTexture, then
  // run the FSR1/sharpen passes on it.
  bool renderCapturedWindow(ID3D11Texture2D* frame, UINT sourceX, UINT sourceY, UINT inputWidth, UINT inputHeight, bool upscale, int sharpness) {
    if (!swapChain || !overlay || !backBufferRtv || !frame || !inputWidth || !inputHeight || sharpness < 0 || sharpness > 100)
      return false;
    copyCapturedWindowFrame(frame, sourceX, sourceY, inputWidth, inputHeight);
    return renderPreparedFrame(inputWidth, inputHeight, upscale, sharpness);
  }

  // Renderer entry point shared by both capture routes. cropTexture already
  // holds the source image: WGC stages a window frame into it, DDA fills it
  // from the duplicated desktop, so neither route owns the shader path.
  bool renderPreparedFrame(UINT inputWidth, UINT inputHeight, bool upscale, int sharpness) {
    if (!swapChain || !overlay || !backBufferRtv || !cropTexture || !cropSrv || !inputWidth || !inputHeight
        || sharpness < 0 || sharpness > 100)
      return false;
    beginRenderedFrame();
    if (!selectBackBufferTarget()) return false;
    ++captureRenders;
    const UINT targetWidth = upscale ? static_cast<UINT>(viewport.right - viewport.left) : inputWidth;
    const UINT targetHeight = upscale ? static_cast<UINT>(viewport.bottom - viewport.top) : inputHeight;
    if (!targetWidth || !targetHeight) return false;

    uint32_t params[24]{};
    const auto setFloat = [&](size_t index, float value) { params[index] = std::bit_cast<uint32_t>(value); };
    if (upscale) {
      const float invInputWidth = 1.0f / inputWidth, invInputHeight = 1.0f / inputHeight;
      setFloat(0, static_cast<float>(inputWidth) / targetWidth);
      setFloat(1, static_cast<float>(inputHeight) / targetHeight);
      setFloat(2, 0.5f * static_cast<float>(inputWidth) / targetWidth - 0.5f);
      setFloat(3, 0.5f * static_cast<float>(inputHeight) / targetHeight - 0.5f);
      setFloat(4, invInputWidth); setFloat(5, invInputHeight); setFloat(6, invInputWidth); setFloat(7, -invInputHeight);
      setFloat(8, -invInputWidth); setFloat(9, 2.0f * invInputHeight); setFloat(10, invInputWidth); setFloat(11, 2.0f * invInputHeight);
      setFloat(13, 4.0f * invInputHeight);
      const bool easuDirectToBackBuffer = sharpness == 0;
      if (!easuDirectToBackBuffer) ensureFsrTarget(scaledTexture, scaledSrv, scaledRtv, targetWidth, targetHeight);
      params[20] = static_cast<uint32_t>(easuDirectToBackBuffer ? viewport.left : 0);
      params[21] = static_cast<uint32_t>(easuDirectToBackBuffer ? viewport.top : 0);
      if (easuDirectToBackBuffer) {
        const float black[4]{0, 0, 0, 1};
        context->OMSetRenderTargets(1, backBufferRtv.GetAddressOf(), nullptr);
        context->ClearRenderTargetView(backBufferRtv.Get(), black);
      }
      D3D11_VIEWPORT passViewport{static_cast<float>(easuDirectToBackBuffer ? viewport.left : 0),
          static_cast<float>(easuDirectToBackBuffer ? viewport.top : 0), static_cast<float>(targetWidth), static_cast<float>(targetHeight), 0, 1};
      context->RSSetState(rasterizer.Get()); context->RSSetViewports(1, &passViewport);
      ID3D11RenderTargetView* easuTarget = easuDirectToBackBuffer ? backBufferRtv.Get() : scaledRtv.Get();
      context->OMSetRenderTargets(1, &easuTarget, nullptr);
      context->VSSetShader(vertexShader.Get(), nullptr, 0); context->PSSetShader(easuPixelShader.Get(), nullptr, 0);
      context->PSSetSamplers(0, 1, fsrSampler.GetAddressOf()); context->PSSetShaderResources(0, 1, cropSrv.GetAddressOf());
      context->PSSetConstantBuffers(0, 1, constants.GetAddressOf());
      context->UpdateSubresource(constants.Get(), 0, nullptr, params, 0, 0);
      context->IASetInputLayout(nullptr); context->IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST); context->Draw(3, 0);
      ID3D11ShaderResourceView* nullView = nullptr; context->PSSetShaderResources(0, 1, &nullView);
      if (easuDirectToBackBuffer) return presentOverlay();
    }

    ID3D11ShaderResourceView* outputView = upscale ? scaledSrv.Get() : cropSrv.Get();
    if (sharpness > 0) {
      const bool sharpenDirectlyToBackBuffer = true;
      const float stops = static_cast<float>(100 - sharpness) * 0.02f;
      params[16] = std::bit_cast<uint32_t>(std::exp2(-stops));
      params[20] = static_cast<uint32_t>(upscale ? viewport.left : 0);
      params[21] = static_cast<uint32_t>(upscale ? viewport.top : 0);
      if (upscale) {
        const float black[4]{0, 0, 0, 1};
        context->OMSetRenderTargets(1, backBufferRtv.GetAddressOf(), nullptr);
        context->ClearRenderTargetView(backBufferRtv.Get(), black);
      }
      D3D11_VIEWPORT passViewport{static_cast<float>(upscale ? viewport.left : 0), static_cast<float>(upscale ? viewport.top : 0),
          static_cast<float>(targetWidth), static_cast<float>(targetHeight), 0, 1};
      context->RSSetState(rasterizer.Get()); context->RSSetViewports(1, &passViewport);
      ID3D11RenderTargetView* targetRtv = sharpenDirectlyToBackBuffer ? backBufferRtv.Get() : rcasRtv.Get();
      context->OMSetRenderTargets(1, &targetRtv, nullptr);
      context->VSSetShader(vertexShader.Get(), nullptr, 0); context->PSSetShader(rcasPixelShader.Get(), nullptr, 0);
      context->PSSetShaderResources(0, 1, &outputView); context->PSSetSamplers(0, 1, fsrSampler.GetAddressOf());
      context->PSSetConstantBuffers(0, 1, constants.GetAddressOf());
      context->UpdateSubresource(constants.Get(), 0, nullptr, params, 0, 0);
      context->IASetInputLayout(nullptr); context->IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST); context->Draw(3, 0);
      ID3D11ShaderResourceView* nullView = nullptr; context->PSSetShaderResources(0, 1, &nullView);
      if (sharpenDirectlyToBackBuffer) return presentOverlay();
      outputView = rcasSrv.Get();
    }

    D3D11_VIEWPORT outputViewport{static_cast<float>(viewport.left), static_cast<float>(viewport.top),
        static_cast<float>(targetWidth), static_cast<float>(targetHeight), 0, 1};
    context->RSSetState(rasterizer.Get()); context->RSSetViewports(1, &outputViewport);
    context->OMSetRenderTargets(1, backBufferRtv.GetAddressOf(), nullptr);
    context->VSSetShader(vertexShader.Get(), nullptr, 0); context->PSSetShader(pixelShader.Get(), nullptr, 0);
    context->PSSetShaderResources(0, 1, &outputView); context->PSSetSamplers(0, 1, sampler.GetAddressOf());
    const float blitParams[24]{1.0f / targetWidth, 1.0f / targetHeight, 0, 0};
    context->UpdateSubresource(constants.Get(), 0, nullptr, blitParams, 0, 0); context->PSSetConstantBuffers(0, 1, constants.GetAddressOf());
    context->IASetInputLayout(nullptr); context->IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST); context->Draw(3, 0);
    ID3D11ShaderResourceView* nullView = nullptr; context->PSSetShaderResources(0, 1, &nullView);
    return presentOverlay();
  }

  bool usesMonitor(HWND target) const {
    if (!output || !target) return false;
    DXGI_OUTPUT_DESC desc{};
    return SUCCEEDED(output->GetDesc(&desc)) && desc.Monitor == MonitorFromWindow(target, MONITOR_DEFAULTTONEAREST) &&
        rectEqual(desc.DesktopCoordinates, outputBounds) && desc.Rotation == outputRotation;
  }

  HWND createOverlayWindow(const RECT& bounds, bool asr) {
    DWORD exStyle = WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
    if (flipPresenter()) {
      // A composed surface cannot hold a hardware plane. The flip presenter is
      // an unredirected HWND with no layered alpha and no window region.
      exStyle |= WS_EX_NOREDIRECTIONBITMAP;
    } else {
      exStyle |= WS_EX_LAYERED;
      if (!asr) exStyle |= WS_EX_TRANSPARENT;
    }
    HWND window = CreateWindowExW(exStyle,
        kOverlayClass, L"", WS_POPUP, bounds.left, bounds.top, static_cast<int>(width), static_cast<int>(height),
        nullptr, nullptr, GetModuleHandleW(nullptr), nullptr);
    if (!window) throw hresult_error(HRESULT_FROM_WIN32(GetLastError()), L"Create overlay window failed");
    if (!flipPresenter()) {
      // The legacy sharpener remains click-through through its layered alpha.
      // ASR owns pointer input and forwards mapped ordinary mouse messages to
      // the game without activation.
      if (!SetLayeredWindowAttributes(window, 0, 255, LWA_ALPHA))
        throw hresult_error(HRESULT_FROM_WIN32(GetLastError()), L"SetLayeredWindowAttributes failed");
    }
    if (probeAffinityEnabled) {
      if (!SetWindowDisplayAffinity(window, WDA_EXCLUDEFROMCAPTURE))
        throw hresult_error(HRESULT_FROM_WIN32(GetLastError()), L"SetWindowDisplayAffinity failed");
      DWORD affinity{};
      if (!GetWindowDisplayAffinity(window, &affinity) || affinity != WDA_EXCLUDEFROMCAPTURE)
        throw hresult_error(HRESULT_FROM_WIN32(GetLastError()), L"Overlay capture exclusion could not be verified");
    } else {
      // --probe-affinity=off: leave the surface capturable so an exclusion-only
      // cause of blocked plane promotion stays separable from the presenter.
      DWORD affinity{};
      const bool readable = GetWindowDisplayAffinity(window, &affinity) != FALSE;
      statusLine(std::string("INFO PROBE affinity=off exclusionApplied=false readback=")
          + (readable ? std::to_string(static_cast<unsigned long>(affinity)) : std::string("unreadable")));
    }
    return window;
  }

  // Returns S_OK when the flip presenter is ready. On failure the partially
  // created objects stay owned by the caller, which decides between the single
  // auto fallback and a fatal explicit-flip failure.
  HRESULT configureFlipSwapChain(const char*& reason) {
    reason = kPresenterReasonCreate;
    ComPtr<IDXGIDevice> dxgiDevice;
    HRESULT hr = device.As(&dxgiDevice);
    if (FAILED(hr)) return hr;
    ComPtr<IDXGIAdapter> baseAdapter;
    if (FAILED(hr = dxgiDevice->GetAdapter(&baseAdapter))) return hr;
    ComPtr<IDXGIFactory2> factory2;
    if (FAILED(hr = baseAdapter->GetParent(IID_PPV_ARGS(&factory2)))) return hr;
    DXGI_SWAP_CHAIN_DESC1 desc{};
    desc.Width = width; desc.Height = height; desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
    desc.SampleDesc.Count = 1; desc.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT;
    desc.BufferCount = 2; desc.Scaling = DXGI_SCALING_STRETCH;
    desc.SwapEffect = DXGI_SWAP_EFFECT_FLIP_DISCARD; desc.AlphaMode = DXGI_ALPHA_MODE_IGNORE;
    // No DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING: the helper is paced by capture
    // admission, never by tearing.
    desc.Flags = DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT;
    ComPtr<IDXGISwapChain1> created;
    if (FAILED(hr = factory2->CreateSwapChainForHwnd(device.Get(), overlay, &desc, nullptr, nullptr, &created)))
      return hr;
    if (FAILED(hr = created.As(&flipSwapChain))) return hr;
    if (FAILED(hr = created.As(&swapChain))) return hr;
    ComPtr<IDXGISwapChain2> latencyChain;
    if (FAILED(hr = created.As(&latencyChain))) return hr;
    if (FAILED(hr = latencyChain->SetMaximumFrameLatency(2))) { reason = kPresenterReasonLatency; return hr; }
    UINT appliedLatency{};
    if (FAILED(hr = latencyChain->GetMaximumFrameLatency(&appliedLatency)) || appliedLatency != 2) {
      reason = kPresenterReasonLatency;
      return FAILED(hr) ? hr : E_FAIL;
    }
    frameLatencyHandle = latencyChain->GetFrameLatencyWaitableObject();
    if (!frameLatencyHandle) { reason = kPresenterReasonLatency; return E_HANDLE; }
    frameAdmitted = false;
    // Seed the target for the buffer the flip chain exposes right now; any
    // further buffer is acquired on first use by selectBackBufferTarget().
    flipTargets.clear();
    if (!selectBackBufferTarget()) { reason = kPresenterReasonTargets; return E_FAIL; }
    return S_OK;
  }

  void configureLegacySwapChain(bool pacedCapture) {
    DXGI_SWAP_CHAIN_DESC sd{}; sd.BufferCount = 2; sd.BufferDesc.Width = width; sd.BufferDesc.Height = height;
    sd.BufferDesc.Format = DXGI_FORMAT_B8G8R8A8_UNORM; sd.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT;
    sd.OutputWindow = overlay; sd.SampleDesc.Count = 1; sd.Windowed = TRUE; sd.SwapEffect = DXGI_SWAP_EFFECT_DISCARD;
    ComPtr<IDXGIDevice> dxgiDevice;
    HRESULT hr = device.As(&dxgiDevice);
    if (FAILED(hr)) throw hresult_error(hr, L"Query IDXGIDevice failed");
    ComPtr<IDXGIAdapter> baseAdapter;
    if (FAILED(hr = dxgiDevice->GetAdapter(&baseAdapter))) throw hresult_error(hr, L"GetAdapter failed");
    ComPtr<IDXGIFactory> parentFactory;
    if (FAILED(hr = baseAdapter->GetParent(IID_PPV_ARGS(&parentFactory)))) throw hresult_error(hr, L"GetParent factory failed");
    if (pacedCapture) {
      // Keep the layered HWND's existing hit-testing behavior. DirectComposition
      // explicitly supports layered targets, while its flip chain avoids the
      // legacy blt copy and exposes admission BEFORE touching the backbuffer.
      ComPtr<IDXGIFactory2> factory2;
      if (FAILED(hr = parentFactory.As(&factory2))) throw hresult_error(hr, L"Query capture swap-chain factory failed");
      DXGI_SWAP_CHAIN_DESC1 desc{};
      desc.Width = width; desc.Height = height; desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
      desc.SampleDesc.Count = 1; desc.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT;
      desc.BufferCount = 2; desc.Scaling = DXGI_SCALING_STRETCH;
      desc.SwapEffect = DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL; desc.AlphaMode = DXGI_ALPHA_MODE_IGNORE;
      // The waitable flag is what makes SetMaximumFrameLatency pace admission.
      // A chain created without it reports a latency that never gates a slot.
      desc.Flags = DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT;
      ComPtr<IDXGISwapChain1> captureSwapChain;
      if (FAILED(hr = factory2->CreateSwapChainForComposition(device.Get(), &desc, nullptr, &captureSwapChain)))
        throw hresult_error(hr, L"Create paced capture swap chain failed");
      if (FAILED(hr = captureSwapChain.As(&swapChain))) throw hresult_error(hr, L"Query capture swap chain failed");
      ComPtr<IDXGISwapChain2> pacedSwapChain;
      if (FAILED(hr = captureSwapChain.As(&pacedSwapChain))) throw hresult_error(hr, L"Query capture frame latency failed");
      const UINT requestedLatency = static_cast<UINT>(g_frameLatency);
      if (FAILED(hr = pacedSwapChain->SetMaximumFrameLatency(requestedLatency)))
        throw hresult_error(hr, L"Set capture frame latency failed");
      UINT appliedLatency{};
      if (FAILED(hr = pacedSwapChain->GetMaximumFrameLatency(&appliedLatency)) || appliedLatency != requestedLatency)
        throw hresult_error(FAILED(hr) ? hr : E_FAIL, L"Verify capture frame latency failed");
      presenterLatency = static_cast<int>(appliedLatency);
      presenterWaitable = true;
      frameLatencyHandle = pacedSwapChain->GetFrameLatencyWaitableObject();
      if (!frameLatencyHandle) throw hresult_error(E_HANDLE, L"Capture frame-latency handle is unavailable");
      frameAdmitted = false;
      if (FAILED(hr = DCompositionCreateDevice(dxgiDevice.Get(), IID_PPV_ARGS(&compositionDevice))))
        throw hresult_error(hr, L"Create capture composition device failed");
      if (FAILED(hr = compositionDevice->CreateTargetForHwnd(overlay, TRUE, &compositionTarget)))
        throw hresult_error(hr, L"Create capture composition target failed");
      if (FAILED(hr = compositionDevice->CreateVisual(&compositionVisual))) throw hresult_error(hr, L"Create capture visual failed");
      if (FAILED(hr = compositionVisual->SetContent(captureSwapChain.Get()))) throw hresult_error(hr, L"Set capture visual content failed");
      if (FAILED(hr = compositionTarget->SetRoot(compositionVisual.Get()))) throw hresult_error(hr, L"Set capture visual root failed");
      if (FAILED(hr = compositionDevice->Commit())) throw hresult_error(hr, L"Commit capture composition failed");
      statusLine("INFO CAPTURE_PRESENT flip-sequential waitable=true maximumFrameLatency="
          + std::to_string(presenterLatency));
    } else {
      // Unpaced legacy swap chain (Desktop Duplication route). The tuning
      // levers apply only to the paced WGC presenter, so no latency is
      // requested or claimed here.
      presenterLatency = 0;
      presenterWaitable = false;
      if (FAILED(hr = parentFactory->CreateSwapChain(device.Get(), &sd, &swapChain)))
        throw hresult_error(hr, L"CreateSwapChain failed");
    }
    ComPtr<ID3D11Texture2D> backBuffer;
    if (FAILED(hr = swapChain->GetBuffer(0, IID_PPV_ARGS(&backBuffer)))) throw hresult_error(hr, L"GetBuffer failed");
    if (FAILED(hr = device->CreateRenderTargetView(backBuffer.Get(), nullptr, &backBufferRtv))) throw hresult_error(hr, L"CreateRenderTargetView failed");
  }

  void createOverlay(const RECT& bounds, HWND target, bool asr, bool pacedCapture = false) {
    if (bounds.right <= bounds.left || bounds.bottom <= bounds.top) throw hresult_error(E_INVALIDARG, L"Invalid DWM window bounds");
    if (!usesMonitor(target)) throw hresult_error(E_NOINTERFACE, L"Foreground window is not on the duplicated Intel output");
    width = static_cast<UINT>(bounds.right - bounds.left);
    height = static_cast<UINT>(bounds.bottom - bounds.top);
    lastTarget = target; lastBounds = bounds; lastAsr = asr; lastPaced = pacedCapture;
    wchar_t statsSetting[2]{};
    captureStatsEnabled = GetEnvironmentVariableW(L"ARC_POWER_CAPTURE_STATS", statsSetting, 2) == 1 && statsSetting[0] == L'1';
    if (captureStatsEnabled) { captureTimings.reserve(4096); captureSubmissionGaps.reserve(4096); }

    bool flipReady = false;
    const char* flipReason = kPresenterReasonCreate;
    HRESULT flipHr = S_OK;
    std::string legacyReason = presenterPreference == PresenterPreference::Auto
        ? kPresenterReasonAutoLegacy : kPresenterReasonRequested;
    HRESULT legacyHr = S_OK;
    if (presenterRequiresFlip(presenterPreference)) {
      presenterPath = PresenterPath::Flip;
      overlay = createOverlayWindow(bounds, asr);
      flipHr = configureFlipSwapChain(flipReason);
      if (SUCCEEDED(flipHr)) {
        flipReady = true;
      } else {
        // An explicit flip request is diagnostic-only and never degrades
        // silently: report it and fail this overlay creation.
        teardownPresenterObjects();
        const PresenterDecision decision = decidePresenter(PresenterPreference::Flip, flipHr, flipReason);
        error(std::string("PRESENTER path=flip-discard-hwnd reason=") + decision.reason + " hr=" + formatHex(flipHr));
        throw hresult_error(flipHr, L"Flip presenter creation failed");
      }
    }
    if (!flipReady) {
      presenterPath = PresenterPath::Legacy;
      overlay = createOverlayWindow(bounds, asr);
      configureLegacySwapChain(pacedCapture);
    }
    std::string presenterLine = presenterReportLine(presenterPath,
        flipReady ? "flip-discard-hwnd" : legacyReason.c_str(), flipReady ? S_OK : legacyHr, captureDecision);
    // Only the paced WGC legacy chain has a verified frame latency; the DDA
    // chain and the flip presenter are deliberately unchanged.
    if (!flipReady && pacedCapture)
      presenterLine += presenterTuningSuffix(presenterLatency, presenterWaitable, g_newestOnly, g_presentCadence);
    statusLine(presenterLine);
    g_overlayHit.flipPresenter = flipPresenter();
    g_overlayHit.interactive = asr;
    g_overlayHit.region = RECT{0, 0, static_cast<LONG>(width), static_cast<LONG>(height)};
    overlayVisible = false;
    presenterPresents = 0;
    presenterStartQpc = 0;
    // A fresh overlay has no rendered image yet: a display tick must wait for
    // the first real frame instead of re-presenting an empty back buffer.
    hasRenderedContent = false;
  }

  void showOverlay() {
    if (!overlay || overlayVisible) return;
    if (probeSuppressShow) {
      // capture-only cell: the output window is created and kept hidden, so it
      // can hold no plane and the compositor never sees it.
      ShowWindow(overlay, SW_HIDE);
      return;
    }
    if (!SetWindowPos(overlay, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW))
      throw hresult_error(HRESULT_FROM_WIN32(GetLastError()), L"Show overlay without activation failed");
    overlayVisible = true;
  }

  void notePresentSuccessful() {
    ++capturePresents; frameAdmitted = false; presentationPending = false;
    // An image has been accepted for display, so a display-cadence tick may
    // re-present it. Set by the accepted Present, never by a render attempt: a
    // rejected present still has its image pending, not on screen.
    hasRenderedContent = true;
    ++presenterPresents;
    if (presenterStartQpc == 0) presenterStartQpc = qpc();
    presenterDeviceLostAttempts = 0;
    if (captureStatsEnabled) {
      const auto now = qpc();
      if (lastSubmissionQpc && captureSubmissionGaps.size() < 4096)
        captureSubmissionGaps.push_back(qpcMs(now - lastSubmissionQpc));
      lastSubmissionQpc = now;
    }
  }

  // A frame that was admitted or rendered but never accepted by Present is a
  // discard. Count it explicitly and release its software admission so no
  // redraw can make an admitted image vanish silently.
  void discardPendingFrame() {
    if (!frameAdmitted && !presentationPending) return;
    ++presentPacing.abandoned;
    if (presentPacing.pendingDepth) --presentPacing.pendingDepth;
    frameAdmitted = false;
    presentationPending = false;
  }

  // Called before a new render overwrites the back buffer. If the previous
  // rendered image was never accepted by Present, this redraw discards it.
  void beginRenderedFrame() {
    if (presentationPending) discardPendingFrame();
  }

  bool presentOverlay() {
    // Time only the DDA cadence probe; the product path keeps the original
    // call shape and makes no extra clock query.
    if (!ddaCadenceEnabled) return presentOverlayInner();
    const long long before = qpc();
    const bool presented = presentOverlayInner();
    ddaPresentTicks += qpc() - before;
    return presented;
  }

  bool presentOverlayInner() {
    if (!swapChain) return false;
    if (probeNoPresent) {
      // capture-only cell: the frame was admitted and rendered, then dropped
      // without a Present. The window exists but was never shown, so it cannot
      // hold a plane. This is a discard by construction; release the admission
      // so capture keeps running.
      discardPendingFrame();
      return true;
    }
    if (flipPresenter()) {
      // Blocking present: on a full queue this waits for the compositor instead
      // of returning WAS_STILL_DRAWING, so an admitted frame is never dropped.
      return completeFlipPresentation(swapChain->Present(0, 0));
    }
    return completePresentation(swapChain->Present(0, DXGI_PRESENT_DO_NOT_WAIT));
  }

  bool completePresentation(HRESULT hr) {
    const PresentApply outcome = applyPresentResult(hr, presentPacing);
    if (outcome == PresentApply::Presented) {
      if (hr == DXGI_STATUS_OCCLUDED) {
        // Legacy semantics: an occluded present displayed nothing, so it is
        // counted separately and retried rather than counted as a present.
        frameAdmitted = false; presentationPending = false;
        return false;
      }
      if (frameLatencyHandle) notePresentSuccessful();
      return true;
    }
    if (hr == DXGI_ERROR_WAS_STILL_DRAWING) {
      // Deferred, not failed: keep the admission and re-present this image.
      ++captureBusy; presentationPending = true;
      return false;
    }
    // A generic failure already counted the discard in applyPresentResult.
    // Clear the admission state before any throw so teardown cannot count the
    // same frame a second time.
    frameAdmitted = false; presentationPending = false;
    // A probe cell must survive a failed Present; the product path still throws.
    if (FAILED(hr) && !probeActive) throw hresult_error(hr, L"Present overlay failed");
    return false;
  }

  bool completeFlipPresentation(HRESULT hr) {
    const PresentApply outcome = applyPresentResult(hr, presentPacing);
    if (outcome == PresentApply::Presented) {
      if (hr == DXGI_STATUS_OCCLUDED) {
        // Occluded still consumes the frame: keep presenting without retrying.
        frameAdmitted = false; presentationPending = false;
        presenterDeviceLostAttempts = 0;
        return true;
      }
      notePresentSuccessful();
      return true;
    }
    if (hr == DXGI_ERROR_WAS_STILL_DRAWING) {
      // Must not happen on a blocking present; keep the admission so the frame
      // is re-presented rather than abandoned.
      ++captureBusy; presentationPending = true;
      return false;
    }
    frameAdmitted = false; presentationPending = false;
    if (outcome == PresentApply::DeviceLost) {
      recoverFlipDevice(hr);
      return true;
    }
    if (!probeActive) throw hresult_error(hr, L"Present overlay failed");
    return false;
  }

  // Max three consecutive device losses, then a fatal. Recovery itself is the
  // existing outer teardown: it drops the capture session so the next iteration
  // recreates the device and the overlay with the same presenter preference.
  void recoverFlipDevice(HRESULT hr) {
    ++presenterDeviceLostAttempts;
    warning("PRESENTER deviceLost hr=" + formatHex(hr) + " attempt=" + std::to_string(presenterDeviceLostAttempts));
    if (presenterDeviceLostAttempts > 3) {
      error("fatal: PRESENTER deviceLost attempts=3 hr=" + formatHex(hr));
      throw std::runtime_error("PRESENTER deviceLost attempts=3");
    }
    throw hresult_error(hr, L"Presenter device lost");
  }

  bool admitCapturedFrame(DWORD timeoutMs) {
    if (probeNoPresent) {
      // capture-only has no presentation queue to pace against: the waitable is
      // only re-signalled by a Present, and this cell never presents. Admitting
      // here would stall after the swap chain's initial free slots.
      if ((probeActive || captureStatsEnabled) && !frameAdmitted) {
        frameAdmitted = true;
        noteAdmission(presentPacing);
      }
      return true;
    }
    if (!frameLatencyHandle || frameAdmitted) return true;
    const DWORD result = MsgWaitForMultipleObjectsEx(1, &frameLatencyHandle, timeoutMs,
        QS_ALLINPUT, MWMO_INPUTAVAILABLE);
    if (result == WAIT_FAILED) throw hresult_error(HRESULT_FROM_WIN32(GetLastError()), L"Wait for capture presentation slot failed");
    if (result != WAIT_OBJECT_0) return false;
    // A ready slot remains ours if WGC has no new frame. Do not wait again and
    // consume a second signal until this frame has actually been presented.
    frameAdmitted = true;
    if (probeActive || captureStatsEnabled) noteAdmission(presentPacing);
    return true;
  }

  void teardownPresenterObjects() noexcept {
    // A frame still admitted or rendered when the overlay is torn down never
    // reached the display. Count that discard before dropping the objects.
    discardPendingFrame();
    compositionVisual.Reset(); compositionTarget.Reset(); compositionDevice.Reset();
    flipTargets.clear(); flipSwapChain.Reset();
    if (frameLatencyHandle) CloseHandle(frameLatencyHandle);
    frameLatencyHandle = nullptr; frameAdmitted = false;
    backBufferRtv.Reset();
    swapChain.Reset();
    if (overlay) DestroyWindow(overlay);
    overlay = nullptr; overlayVisible = false;
    g_overlayHit = OverlayHitState{};
  }

  void destroyOverlay() noexcept {
    // Include any still-pending frame in the summary, then tear down.
    discardPendingFrame();
    if ((captureStatsEnabled || probeActive) && frameLatencyHandle) {
      probePresentedFps = (presenterStartQpc && presenterPresents)
          ? static_cast<double>(presenterPresents) * 1000.0 / qpcMs(qpc() - presenterStartQpc) : 0.0;
      try {
        statusLine("INFO CAPTURE_SUMMARY renders=" + std::to_string(captureRenders)
            + " presents=" + std::to_string(capturePresents) + " busy=" + std::to_string(captureBusy)
            + " retryAttempts=" + std::to_string(captureRetries)
            + " abandoned=" + std::to_string(presentPacing.abandoned)
            + " presentStillDrawing=" + std::to_string(presentPacing.stillDrawing)
            + " presentFailures=" + std::to_string(presentPacing.failures)
            + " presentOccluded=" + std::to_string(presentPacing.occluded)
            + " superseded=" + std::to_string(presentPacing.superseded)
            + " duplicatePresents=" + std::to_string(presentPacing.duplicatePresents)
            + " presentedFps=" + formatFixed(probePresentedFps, 2)
            + " softwareAdmissionDepthMax=" + std::to_string(presentPacing.admissionDepthMax)
            + " cadence=" + presentCadenceName(g_presentCadence));
        reportCaptureTimings();
      } catch (...) {}
    }
    captureStatsEnabled = false;
    captureTimings.clear(); captureSubmissionGaps.clear(); lastCaptureTimestamp = lastSubmissionQpc = 0;
    captureRenders = capturePresents = captureBusy = captureRetries = 0;
    clearMouseForwarding(overlay);
    cropSrv.Reset(); cropTexture.Reset(); cropFormat = DXGI_FORMAT_UNKNOWN;
    horizontalSrv.Reset(); horizontalRtv.Reset(); horizontalTexture.Reset(); scaledSrv.Reset(); scaledRtv.Reset(); scaledTexture.Reset(); rcasSrv.Reset(); rcasRtv.Reset(); rcasTexture.Reset();
    if (context) context->OMSetRenderTargets(0, nullptr, nullptr);
    teardownPresenterObjects();
    width = height = sourceWidth = sourceHeight = 0; viewport = {}; hitRegion = {}; hitRegionApplied = false; asrMode = false;
    sourceRefreshPending = true; presentationPending = false; hasRenderedContent = false;
  }

  // Keep side bars out of the window shape so desktop/taskbar hit testing passes through there.
  void setOverlayHitRegion(const RECT& region) {
    if (!overlay || (hitRegionApplied && rectEqual(hitRegion, region))) return;
    if (flipPresenter()) {
      // SetWindowRgn forces composition, so the flip path keeps the shape for
      // WM_NCHITTEST instead of applying a window region.
      g_overlayHit.region = region;
      hitRegion = region; hitRegionApplied = true;
      return;
    }
    HRGN shape = CreateRectRgn(region.left, region.top, region.right, region.bottom);
    if (!shape) throw hresult_error(HRESULT_FROM_WIN32(GetLastError()), L"Create ASR overlay input region failed");
    if (!SetWindowRgn(overlay, shape, TRUE)) {
      DeleteObject(shape);
      throw hresult_error(HRESULT_FROM_WIN32(GetLastError()), L"Set ASR overlay input region failed");
    }
    hitRegion = region;
    hitRegionApplied = true;
  }

  // Flip model alternates buffers, so the RTV must follow the current back
  // buffer. The legacy presenter keeps its single GetBuffer(0) target.
  bool selectBackBufferTarget() {
    if (!flipPresenter()) return true;
    if (!flipSwapChain || !swapChain) return false;
    const UINT index = flipSwapChain->GetCurrentBackBufferIndex();
    ComPtr<ID3D11Texture2D> buffer;
    HRESULT hr = swapChain->GetBuffer(index, IID_PPV_ARGS(&buffer));
    if (FAILED(hr)) {
      // Some DX11 flip drivers only expose the current buffer through index 0
      // and keep GetCurrentBackBufferIndex at 0.
      if (index == 0 || FAILED(hr = swapChain->GetBuffer(0, IID_PPV_ARGS(&buffer)))) return false;
    }
    for (const auto& target : flipTargets) {
      if (target.texture == buffer.Get()) { backBufferRtv = target.rtv; return true; }
    }
    flipTargets.clear();  // the exposed buffer changed: stale targets cannot be presented
    FlipTarget target;
    target.texture = buffer.Get();
    target.index = index;
    if (FAILED(hr = device->CreateRenderTargetView(buffer.Get(), nullptr, &target.rtv))) return false;
    flipTargets.push_back(std::move(target));
    backBufferRtv = flipTargets.front().rtv;
    return true;
  }

  bool render(ID3D11Texture2D* source, UINT sourceWidth, UINT sourceHeight, int percent) {
    if (!swapChain || !overlay || !backBufferRtv || !cropSrv) return false;
    beginRenderedFrame();
    if (!selectBackBufferTarget()) return false;
    D3D11_TEXTURE2D_DESC sourceDesc{}; source->GetDesc(&sourceDesc);
    D3D11_VIEWPORT vp{0,0,static_cast<float>(width),static_cast<float>(height),0,1};
    context->RSSetState(rasterizer.Get()); context->RSSetViewports(1, &vp);
    context->OMSetRenderTargets(1, backBufferRtv.GetAddressOf(), nullptr);
    context->VSSetShader(vertexShader.Get(), nullptr, 0); context->PSSetShader(pixelShader.Get(), nullptr, 0);
    context->PSSetShaderResources(0, 1, cropSrv.GetAddressOf()); context->PSSetSamplers(0, 1, sampler.GetAddressOf());
    const float params[24]{1.0f / static_cast<float>(sourceWidth), 1.0f / static_cast<float>(sourceHeight), static_cast<float>(percent) / 100.0f, 0};
    context->UpdateSubresource(constants.Get(), 0, nullptr, params, 0, 0); context->PSSetConstantBuffers(0, 1, constants.GetAddressOf());
    context->IASetInputLayout(nullptr); context->IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST); context->Draw(3, 0);
    ID3D11ShaderResourceView* nullView = nullptr; context->PSSetShaderResources(0, 1, &nullView);
    return presentOverlay();
  }

  bool renderASR(ID3D11Texture2D* source, UINT inputWidth, UINT inputHeight) {
    if (!swapChain || !overlay || !backBufferRtv || !cropSrv || !inputWidth || !inputHeight) return false;
    beginRenderedFrame();
    if (!selectBackBufferTarget()) return false;
    const UINT targetWidth = static_cast<UINT>(viewport.right - viewport.left);
    const UINT targetHeight = static_cast<UINT>(viewport.bottom - viewport.top);
    if (!targetWidth || !targetHeight) return false;
    HRESULT hr;
    D3D11_TEXTURE2D_DESC textureDesc{};
    if (horizontalTexture) horizontalTexture->GetDesc(&textureDesc);
    D3D11_TEXTURE2D_DESC scaledDesc{};
    if (scaledTexture) scaledTexture->GetDesc(&scaledDesc);
    if (!horizontalTexture || textureDesc.Width != targetWidth || textureDesc.Height != inputHeight ||
        !scaledTexture || scaledDesc.Width != targetWidth || scaledDesc.Height != targetHeight || cropFormat == DXGI_FORMAT_UNKNOWN) {
      horizontalSrv.Reset(); horizontalRtv.Reset(); horizontalTexture.Reset(); scaledSrv.Reset(); scaledRtv.Reset(); scaledTexture.Reset();
      D3D11_TEXTURE2D_DESC desc{}; desc.Width = targetWidth; desc.Height = inputHeight; desc.MipLevels = 1; desc.ArraySize = 1;
      desc.Format = cropFormat; desc.SampleDesc.Count = 1; desc.Usage = D3D11_USAGE_DEFAULT;
      desc.BindFlags = D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET;
      if (FAILED(hr = device->CreateTexture2D(&desc, nullptr, &horizontalTexture))) throw hresult_error(hr, L"Create Lanczos horizontal texture failed");
      if (FAILED(hr = device->CreateShaderResourceView(horizontalTexture.Get(), nullptr, &horizontalSrv))) throw hresult_error(hr, L"Create Lanczos horizontal SRV failed");
      if (FAILED(hr = device->CreateRenderTargetView(horizontalTexture.Get(), nullptr, &horizontalRtv))) throw hresult_error(hr, L"Create Lanczos horizontal RTV failed");
      desc.Height = targetHeight;
      if (FAILED(hr = device->CreateTexture2D(&desc, nullptr, &scaledTexture))) throw hresult_error(hr, L"Create Lanczos output texture failed");
      if (FAILED(hr = device->CreateShaderResourceView(scaledTexture.Get(), nullptr, &scaledSrv))) throw hresult_error(hr, L"Create Lanczos output SRV failed");
      if (FAILED(hr = device->CreateRenderTargetView(scaledTexture.Get(), nullptr, &scaledRtv))) throw hresult_error(hr, L"Create Lanczos output RTV failed");
    }
    context->RSSetState(rasterizer.Get());
    context->VSSetShader(vertexShader.Get(), nullptr, 0);
    context->PSSetShader(lanczosPixelShader.Get(), nullptr, 0);
    context->PSSetSamplers(0, 1, sampler.GetAddressOf());
    context->IASetInputLayout(nullptr); context->IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
    float params[24]{static_cast<float>(inputWidth), static_cast<float>(inputHeight), static_cast<float>(targetWidth), static_cast<float>(targetHeight), 0,0,0,0};
    ID3D11ShaderResourceView* sourceView = cropSrv.Get();
    ID3D11RenderTargetView* targetView = horizontalRtv.Get();
    D3D11_VIEWPORT passViewport{0,0,static_cast<float>(targetWidth),static_cast<float>(inputHeight),0,1};
    context->RSSetViewports(1, &passViewport); context->OMSetRenderTargets(1, &targetView, nullptr);
    context->PSSetShaderResources(0, 1, &sourceView); params[4] = 0;
    context->UpdateSubresource(constants.Get(), 0, nullptr, params, 0, 0); context->PSSetConstantBuffers(0, 1, constants.GetAddressOf()); context->Draw(3, 0);
    ID3D11ShaderResourceView* nullView = nullptr; context->PSSetShaderResources(0, 1, &nullView);
    sourceView = horizontalSrv.Get(); targetView = scaledRtv.Get(); params[4] = 1;
    passViewport = D3D11_VIEWPORT{0,0,static_cast<float>(targetWidth),static_cast<float>(targetHeight),0,1};
    context->RSSetViewports(1, &passViewport); context->OMSetRenderTargets(1, &targetView, nullptr);
    context->PSSetShaderResources(0, 1, &sourceView);
    context->UpdateSubresource(constants.Get(), 0, nullptr, params, 0, 0); context->Draw(3, 0);
    context->PSSetShaderResources(0, 1, &nullView);

    const float black[4]{0,0,0,1}; context->OMSetRenderTargets(1, backBufferRtv.GetAddressOf(), nullptr);
    context->ClearRenderTargetView(backBufferRtv.Get(), black);
    D3D11_VIEWPORT outputViewport{static_cast<float>(viewport.left), static_cast<float>(viewport.top), static_cast<float>(targetWidth), static_cast<float>(targetHeight),0,1};
    context->RSSetViewports(1, &outputViewport); context->PSSetShader(pixelShader.Get(), nullptr, 0);
    context->PSSetShaderResources(0, 1, scaledSrv.GetAddressOf());
    const float sharpenParams[24]{1.0f / targetWidth, 1.0f / targetHeight, 0, 0};
    context->UpdateSubresource(constants.Get(), 0, nullptr, sharpenParams, 0, 0); context->Draw(3, 0);
    context->PSSetShaderResources(0, 1, &nullView);
    return presentOverlay();
  }
};

// CPU-only probe: pins the DDA cadence counters and the exact report line.
// Synthetic timings only; it never opens a duplication session.
bool nativeDdaCadenceProbe() {
  Runtime runtime;
  runtime.ddaCadenceEnabled = true;
  LARGE_INTEGER frequency{};
  QueryPerformanceFrequency(&frequency);
  const long long oneMs = (std::max)(1LL, frequency.QuadPart / 1000);
  const long long base = Runtime::qpc();
  // Pretend the session began one second ago so the report has a sane span.
  runtime.ddaCadenceStartQpc = base - 1000 * oneMs;
  runtime.noteDdaAcquire(base, base + 2 * oneMs, S_OK);
  runtime.noteDdaAcquire(base + 2 * oneMs, base + 4 * oneMs, DXGI_ERROR_WAIT_TIMEOUT);
  runtime.noteDdaAcquire(base + 4 * oneMs, base + 5 * oneMs, S_OK);
  runtime.noteDdaIdleWait(base + 6 * oneMs, base + 8 * oneMs);
  runtime.noteDdaIdleWait(base + 8 * oneMs, base + 10 * oneMs);
  runtime.ddaPresentTicks = 5 * oneMs;
  bool valid = runtime.ddaAcquires == 3 && runtime.ddaFrames == 2
      && runtime.ddaTimeouts == 1 && runtime.ddaIdleWaits == 2
      && runtime.ddaAcquireTicks == 5 * oneMs && runtime.ddaIdleWaitTicks == 4 * oneMs
      && runtime.ddaPresentTicks == 5 * oneMs
      && runtime.ddaCadenceStartQpc == base - 1000 * oneMs;
  runtime.reportDdaCadence();
  valid = valid && runtime.ddaAcquires == 0 && runtime.ddaFrames == 0 && runtime.ddaTimeouts == 0
      && runtime.ddaIdleWaits == 0 && runtime.ddaCadenceStartQpc == 0;
  if (!valid) { error("dda-cadence probe failed"); return false; }
  std::cout << "dda-cadence-probe PASS acquires=3 frames=2 timeouts=1 idleWaits=2 reset=1" << std::endl;
  return true;
}


// CPU-only regression probe: no device, capture session, window or input hook.
bool nativeCapturePacingProbe() {
  Runtime runtime;
  runtime.frameLatencyHandle = CreateEventW(nullptr, FALSE, TRUE, nullptr);
  if (!runtime.frameLatencyHandle) return false;
  bool valid = runtime.admitCapturedFrame(0) && runtime.frameAdmitted;
  // No source frame arrived: the consumed auto-reset signal must stay latched.
  valid = valid && WaitForSingleObject(runtime.frameLatencyHandle, 0) == WAIT_TIMEOUT
      && runtime.admitCapturedFrame(0);
  valid = valid && !runtime.completePresentation(DXGI_ERROR_WAS_STILL_DRAWING)
      && runtime.presentationPending && runtime.frameAdmitted && runtime.admitCapturedFrame(0);
  valid = valid && runtime.completePresentation(S_OK) && !runtime.presentationPending
      && !runtime.frameAdmitted && !runtime.admitCapturedFrame(0);
  // Successful output cannot be replayed while waiting for a new source frame.
  SetEvent(runtime.frameLatencyHandle);
  valid = valid && runtime.admitCapturedFrame(0) && !runtime.presentationPending;
  runtime.presentationPending = true;
  runtime.destroyOverlay();
  valid = valid && !runtime.frameLatencyHandle && !runtime.frameAdmitted && !runtime.presentationPending;

  // Admission depth is derived from real admissions, never seeded. This is the
  // helper's software admission depth, not the DXGI/DWM queue depth.
  PresentPacing admitted;
  noteAdmission(admitted);
  noteAdmission(admitted);
  valid = valid && admitted.pendingDepth == 2 && admitted.admissionDepthMax == 2;
  valid = valid && applyPresentResult(S_OK, admitted) == PresentApply::Presented
      && admitted.abandoned == 0 && admitted.presented == 1 && admitted.pendingDepth == 1;
  valid = valid && applyPresentResult(S_OK, admitted) == PresentApply::Presented
      && admitted.presented == 2 && admitted.pendingDepth == 0 && admitted.admissionDepthMax == 2;

  // A full software admission must BLOCK, never abandon: a successful present
  // clears the admission without incrementing abandoned.
  PresentPacing fullQueue;
  noteAdmission(fullQueue);
  valid = valid && applyPresentResult(S_OK, fullQueue) == PresentApply::Presented
      && fullQueue.abandoned == 0 && fullQueue.presented == 1 && fullQueue.pendingDepth == 0
      && fullQueue.admissionDepthMax == 1;
  // A spurious rejection on the blocking path defers the admitted frame; it is
  // re-presented, never dropped.
  PresentPacing spuriousBusy;
  noteAdmission(spuriousBusy);
  valid = valid && applyPresentResult(DXGI_ERROR_WAS_STILL_DRAWING, spuriousBusy) == PresentApply::Deferred
      && spuriousBusy.abandoned == 0 && spuriousBusy.pendingDepth == 1 && spuriousBusy.stillDrawing == 1;
  // Legacy DO_NOT_WAIT also deferred instead of abandoning.
  PresentPacing legacyBusy;
  noteAdmission(legacyBusy);
  valid = valid && applyPresentResult(DXGI_ERROR_WAS_STILL_DRAWING, legacyBusy) == PresentApply::Deferred
      && legacyBusy.abandoned == 0 && legacyBusy.pendingDepth == 1;
  // A device loss discards the admitted frame.
  PresentPacing deviceLost;
  noteAdmission(deviceLost);
  valid = valid && applyPresentResult(DXGI_ERROR_DEVICE_REMOVED, deviceLost) == PresentApply::DeviceLost
      && deviceLost.abandoned == 1 && deviceLost.failures == 1 && deviceLost.pendingDepth == 0;
  // A generic Present failure also discards the rendered frame; abandoned must
  // increment, not be hidden behind a later redraw.
  PresentPacing genericFailure;
  noteAdmission(genericFailure);
  valid = valid && applyPresentResult(E_FAIL, genericFailure) == PresentApply::Deferred
      && genericFailure.abandoned == 1 && genericFailure.failures == 1 && genericFailure.pendingDepth == 0;
  // Through the real completion path the discard is counted once, and a later
  // teardown must not count the same frame again.
  Runtime failedFrame;
  failedFrame.probeActive = true;
  failedFrame.frameAdmitted = true;
  noteAdmission(failedFrame.presentPacing);
  valid = valid && !failedFrame.completePresentation(E_FAIL)
      && failedFrame.presentPacing.abandoned == 1 && failedFrame.presentPacing.pendingDepth == 0
      && !failedFrame.frameAdmitted && !failedFrame.presentationPending;
  failedFrame.teardownPresenterObjects();
  valid = valid && failedFrame.presentPacing.abandoned == 1;
  // The product path throws after counting; teardown must still not double-count.
  Runtime throwingFailure;
  throwingFailure.frameAdmitted = true;
  noteAdmission(throwingFailure.presentPacing);
  bool failureThrew = false;
  try { throwingFailure.completePresentation(E_FAIL); } catch (const hresult_error&) { failureThrew = true; }
  throwingFailure.teardownPresenterObjects();
  valid = valid && failureThrew && throwingFailure.presentPacing.abandoned == 1;

  // A redraw that replaces a still-pending (busy) image counts the discard.
  Runtime redraw;
  redraw.frameAdmitted = true;
  redraw.presentationPending = true;
  noteAdmission(redraw.presentPacing);
  redraw.beginRenderedFrame();
  valid = valid && redraw.presentPacing.abandoned == 1 && redraw.presentPacing.pendingDepth == 0
      && !redraw.frameAdmitted && !redraw.presentationPending;
  // Teardown with a pending frame counts it too.
  Runtime teardown;
  teardown.frameAdmitted = true;
  teardown.presentationPending = true;
  noteAdmission(teardown.presentPacing);
  teardown.teardownPresenterObjects();
  valid = valid && teardown.presentPacing.abandoned == 1 && teardown.presentPacing.pendingDepth == 0
      && !teardown.frameAdmitted && !teardown.presentationPending;

  valid = valid && !WindowCapture::configureMinUpdateInterval(nullptr, nullptr);
  std::cout << "capture-pacing-probe " << (valid ? "PASS" : "FAIL")
      << " flipFullQueueAbandoned=" << fullQueue.abandoned
      << " flipFullQueueBlocked=1"
      << " admissionDepthMax=" << admitted.admissionDepthMax
      << " discarded=" << (genericFailure.abandoned + redraw.presentPacing.abandoned
          + teardown.presentPacing.abandoned)
      << std::endl;
  return valid;
}

// CPU-only probe: proves the newest-only drain renders the newest queued frame
// and counts every superseded one, with no capture device. The fake source is
// the smallest possible FrameType: an id plus valid()/close()/move.
struct ProbeCaptureFrame {
  int id{};
  bool open{};
  ProbeCaptureFrame() = default;
  explicit ProbeCaptureFrame(int value) : id(value), open(true) {}
  bool valid() const noexcept { return open; }
  void close() noexcept { open = false; }
  ProbeCaptureFrame(const ProbeCaptureFrame&) = delete;
  ProbeCaptureFrame& operator=(const ProbeCaptureFrame&) = delete;
  ProbeCaptureFrame(ProbeCaptureFrame&& other) noexcept
      : id(std::exchange(other.id, 0)), open(std::exchange(other.open, false)) {}
  ProbeCaptureFrame& operator=(ProbeCaptureFrame&& other) noexcept {
    if (this != &other) {
      close();
      id = std::exchange(other.id, 0);
      open = std::exchange(other.open, false);
    }
    return *this;
  }
};

bool nativeNewestFrameProbe() {
  const auto runDrain = [](const std::vector<int>& queued, bool newestOnly,
      unsigned long long& superseded) {
    size_t next = 0;
    auto fetch = [&]() -> ProbeCaptureFrame {
      if (next >= queued.size()) return ProbeCaptureFrame{};
      return ProbeCaptureFrame(queued[next++]);
    };
    return drainCapturedFrames<ProbeCaptureFrame>(fetch, 8, newestOnly, superseded);
  };

  // Newer frame queued behind an older one: keep the newest, count the older.
  unsigned long long superseded = 0;
  ProbeCaptureFrame newest = runDrain({1, 2}, true, superseded);
  bool valid = newest.valid() && newest.id == 2 && superseded == 1;
  // Three queued: two superseded, the third rendered.
  superseded = 0;
  newest = runDrain({1, 2, 3}, true, superseded);
  valid = valid && newest.valid() && newest.id == 3 && superseded == 2;
  // A single frame is never superseded.
  superseded = 0;
  newest = runDrain({7}, true, superseded);
  valid = valid && newest.valid() && newest.id == 7 && superseded == 0;
  // Lever off keeps today's bounded behaviour and counts nothing.
  superseded = 0;
  newest = runDrain({4, 5}, false, superseded);
  valid = valid && newest.valid() && newest.id == 5 && superseded == 0;
  // An empty queue keeps no frame and counts nothing.
  superseded = 0;
  newest = runDrain({}, true, superseded);
  valid = valid && !newest.valid() && superseded == 0;
  // The counter is separate from abandoned: a capture-side discard never
  // touches present admission accounting.
  PresentPacing pacing;
  pacing.superseded = 2;
  valid = valid && pacing.abandoned == 0 && pacing.presented == 0;
  if (!valid) { error("newest-frame probe failed"); return false; }
  std::cout << "newest-frame-probe PASS queued=3 kept=3 superseded=2 defaultSuperseded=0 singleSuperseded=0" << std::endl;
  return true;
}

// CPU-only probe: the display-cadence decision table plus a synthetic tick
// sequence. It proves that a display tick with no new capture presents the
// already-rendered texture (a duplicate) and that the shader runs only for real
// captures, so renders stay fewer than presents. No device, capture session,
// window or input hook is created.
bool nativePresentCadenceProbe() {
  bool valid = cadenceAction(PresentCadence::Source, true, false) == CadenceAction::Render
      && cadenceAction(PresentCadence::Source, true, true) == CadenceAction::Render
      && cadenceAction(PresentCadence::Source, false, true) == CadenceAction::Wait
      && cadenceAction(PresentCadence::Source, false, false) == CadenceAction::Wait;
  valid = valid && cadenceAction(PresentCadence::Display, true, false) == CadenceAction::Render
      && cadenceAction(PresentCadence::Display, true, true) == CadenceAction::Render
      && cadenceAction(PresentCadence::Display, false, true) == CadenceAction::PresentDuplicate
      && cadenceAction(PresentCadence::Display, false, false) == CadenceAction::Wait;

  // 60 display ticks (60 Hz) against a 30 fps capture source, plus one burst of
  // three queued captures at tick 20. Each tick grants one presentation slot.
  struct SyntheticTick { unsigned queued; };
  std::vector<SyntheticTick> ticks(60, SyntheticTick{0});
  for (size_t index = 0; index < ticks.size(); index += 2) ticks[index] = SyntheticTick{1};
  ticks[20] = SyntheticTick{3};

  struct CadenceTally {
    unsigned long long ticks{}, renders{}, presents{}, duplicates{}, superseded{};
  };
  const auto runTicks = [&](PresentCadence setting) {
    CadenceTally tally;
    bool hasContent = false;
    for (const auto& tick : ticks) {
      ++tally.ticks;
      const CadenceAction action = cadenceAction(setting, tick.queued > 0, hasContent);
      if (action == CadenceAction::Render) {
        ++tally.renders;
        ++tally.presents;
        tally.superseded += tick.queued > 1 ? tick.queued - 1 : 0;
        hasContent = true;
      } else if (action == CadenceAction::PresentDuplicate) {
        ++tally.presents;
        ++tally.duplicates;
      }
    }
    return tally;
  };
  const CadenceTally display = runTicks(PresentCadence::Display);
  const CadenceTally source = runTicks(PresentCadence::Source);

  // display: one present per tick, a render only where a capture existed.
  valid = valid && display.ticks == 60 && display.renders == 30 && display.presents == 60
      && display.duplicates == 30 && display.superseded == 2;
  valid = valid && display.renders < display.presents
      && display.duplicates == display.presents - display.renders;
  // source: unchanged, one present per render, duplicates impossible.
  valid = valid && source.renders == 30 && source.presents == 30 && source.duplicates == 0
      && source.superseded == 2;
  // Shader cost stays proportional to real captures: identical render count.
  valid = valid && display.renders == source.renders;
  if (!valid) { error("present-cadence probe failed"); return false; }
  std::cout << "present-cadence-probe PASS ticks=" << display.ticks
      << " display(renders=" << display.renders << " presents=" << display.presents
      << " duplicatePresents=" << display.duplicates << " superseded=" << display.superseded << ")"
      << " source(renders=" << source.renders << " presents=" << source.presents
      << " duplicatePresents=" << source.duplicates << " superseded=" << source.superseded << ")"
      << std::endl;
  return true;
}

// Both overrides are short ASCII words; anything unreadable behaves as absent.
std::string environmentText(const wchar_t* name) {
  wchar_t value[16]{};
  const DWORD length = GetEnvironmentVariableW(name, value, static_cast<DWORD>(std::size(value)));
  if (!length || length >= std::size(value)) return {};
  std::string narrow;
  for (DWORD index = 0; index < length; ++index) {
    if (value[index] > 127) return {};
    narrow.push_back(static_cast<char>(value[index]));
  }
  return narrow;
}

std::string presenterEnvironmentValue() { return environmentText(L"ARC_POWER_PRESENTER"); }
std::string captureEnvironmentValue() { return environmentText(L"ARC_POWER_CAPTURE"); }
std::string frameLatencyEnvironmentValue() { return environmentText(L"ARC_POWER_FRAME_LATENCY"); }
std::string newestOnlyEnvironmentValue() { return environmentText(L"ARC_POWER_NEWEST_ONLY"); }

// CPU-only probe: pins the selection table, the env/CLI precedence and the
// exact reporting lines without creating a device or a window.
bool nativePresenterSelectionProbe() {
  PresenterPreference preference{PresenterPreference::Legacy};
  bool valid = parsePresenterPreference("auto", preference) && preference == PresenterPreference::Auto;
  valid = valid && parsePresenterPreference("flip", preference) && preference == PresenterPreference::Flip;
  valid = valid && parsePresenterPreference("legacy", preference) && preference == PresenterPreference::Legacy;
  valid = valid && !parsePresenterPreference("", preference) && !parsePresenterPreference("FLIP", preference)
      && !parsePresenterPreference("auto ", preference);

  const PresenterChoice cliWins = presenterChoice("flip", true, "legacy", true);
  valid = valid && cliWins.valid && cliWins.preference == PresenterPreference::Flip
      && std::string(cliWins.source) == "cli";
  const PresenterChoice envOnly = presenterChoice("", false, "legacy", true);
  valid = valid && envOnly.valid && envOnly.preference == PresenterPreference::Legacy
      && std::string(envOnly.source) == "env";
  const PresenterChoice defaults = presenterChoice("", false, "", false);
  valid = valid && defaults.valid && defaults.preference == PresenterPreference::Auto
      && std::string(defaults.source) == "default";
  valid = valid && !presenterChoice("bogus", true, "flip", true).valid;
  const PresenterChoice badEnv = presenterChoice("", false, "bogus", true);
  valid = valid && !badEnv.valid && badEnv.preference == PresenterPreference::Auto;
  // Environment flip is rejected: an inherited environment cannot select the
  // diagnostic presenter.
  const PresenterChoice envFlip = presenterChoice("", false, "flip", true);
  valid = valid && !envFlip.valid && envFlip.preference == PresenterPreference::Auto;

  // The real environment read is exercised and restored around the probe.
  wchar_t saved[16]{};
  const DWORD savedLength = GetEnvironmentVariableW(L"ARC_POWER_PRESENTER", saved, static_cast<DWORD>(std::size(saved)));
  SetEnvironmentVariableW(L"ARC_POWER_PRESENTER", L"legacy");
  const std::string envText = presenterEnvironmentValue();
  valid = valid && envText == "legacy";
  const PresenterChoice envChoice = presenterChoice("", false, envText, !envText.empty());
  valid = valid && envChoice.preference == PresenterPreference::Legacy && std::string(envChoice.source) == "env";
  valid = valid && presenterChoice("flip", true, envText, true).preference == PresenterPreference::Flip;
  // The same real read with flip must be rejected, not honoured.
  SetEnvironmentVariableW(L"ARC_POWER_PRESENTER", L"flip");
  const std::string envFlipText = presenterEnvironmentValue();
  const PresenterChoice envFlipChoice = presenterChoice("", false, envFlipText, !envFlipText.empty());
  valid = valid && envFlipText == "flip" && !envFlipChoice.valid
      && envFlipChoice.preference == PresenterPreference::Auto;
  if (savedLength && savedLength < std::size(saved)) SetEnvironmentVariableW(L"ARC_POWER_PRESENTER", saved);
  else SetEnvironmentVariableW(L"ARC_POWER_PRESENTER", nullptr);

  const PresenterDecision legacy = decidePresenter(PresenterPreference::Legacy, S_OK, kPresenterReasonCreate);
  valid = valid && legacy.path == PresenterPath::Legacy && !legacy.fallback && !legacy.fatal
      && std::string(legacy.reason) == kPresenterReasonRequested;
  // auto resolves to the shipped legacy presenter and never attempts flip, even
  // if a flip HRESULT is supplied.
  const PresenterDecision autoLegacy = decidePresenter(PresenterPreference::Auto, S_OK, kPresenterReasonCreate);
  valid = valid && autoLegacy.path == PresenterPath::Legacy && !autoLegacy.fallback && !autoLegacy.fatal
      && std::string(autoLegacy.reason) == kPresenterReasonAutoLegacy;
  const PresenterDecision autoAfterFlipFailure =
      decidePresenter(PresenterPreference::Auto, E_FAIL, kPresenterReasonLatency);
  valid = valid && autoAfterFlipFailure.path == PresenterPath::Legacy && !autoAfterFlipFailure.fallback
      && !autoAfterFlipFailure.fatal && std::string(autoAfterFlipFailure.reason) == kPresenterReasonAutoLegacy;
  // Only an explicit flip request may attempt the diagnostic presenter.
  valid = valid && !presenterRequiresFlip(PresenterPreference::Auto)
      && !presenterRequiresFlip(PresenterPreference::Legacy)
      && presenterRequiresFlip(PresenterPreference::Flip);
  const PresenterDecision flipFatal = decidePresenter(PresenterPreference::Flip, E_FAIL, kPresenterReasonLatency);
  valid = valid && flipFatal.path == PresenterPath::Flip && !flipFatal.fallback && flipFatal.fatal
      && std::string(flipFatal.reason) == kPresenterReasonLatency;
  // Device-lost is a flip failure like any other; explicit flips are fatal and
  // auto never reaches flip at all.
  valid = valid && decidePresenter(PresenterPreference::Flip, DXGI_ERROR_DEVICE_REMOVED, kPresenterReasonCreate).fatal;

  // ------------------------------------------------ capture-route override
  CapturePreference capturePreference{CapturePreference::Dda};
  valid = valid && parseCapturePreference("auto", capturePreference) && capturePreference == CapturePreference::Auto;
  valid = valid && parseCapturePreference("wgc", capturePreference) && capturePreference == CapturePreference::Wgc;
  valid = valid && parseCapturePreference("dda", capturePreference) && capturePreference == CapturePreference::Dda;
  valid = valid && !parseCapturePreference("", capturePreference) && !parseCapturePreference("WGC", capturePreference)
      && !parseCapturePreference("wgc ", capturePreference) && !parseCapturePreference("desktop", capturePreference);

  const CaptureChoice captureCliWins = captureChoice("dda", true, "wgc", true);
  valid = valid && captureCliWins.valid && captureCliWins.preference == CapturePreference::Dda
      && std::string(captureCliWins.source) == "cli";
  const CaptureChoice captureEnvOnly = captureChoice("", false, "dda", true);
  valid = valid && captureEnvOnly.valid && captureEnvOnly.preference == CapturePreference::Dda
      && std::string(captureEnvOnly.source) == "env";
  const CaptureChoice captureDefaults = captureChoice("", false, "", false);
  valid = valid && captureDefaults.valid && captureDefaults.preference == CapturePreference::Auto
      && std::string(captureDefaults.source) == "default";
  // Unknown values are never fatal: they warn and behave as auto.
  const CaptureChoice captureBadCli = captureChoice("bogus", true, "dda", true);
  valid = valid && !captureBadCli.valid && captureBadCli.preference == CapturePreference::Auto;
  const CaptureChoice captureBadEnv = captureChoice("", false, "bogus", true);
  valid = valid && !captureBadEnv.valid && captureBadEnv.preference == CapturePreference::Auto;

  // The real environment read is exercised and restored around the probe.
  wchar_t savedCapture[16]{};
  const DWORD savedCaptureLength = GetEnvironmentVariableW(L"ARC_POWER_CAPTURE", savedCapture,
      static_cast<DWORD>(std::size(savedCapture)));
  SetEnvironmentVariableW(L"ARC_POWER_CAPTURE", L"dda");
  const std::string captureEnvText = captureEnvironmentValue();
  valid = valid && captureEnvText == "dda";
  const CaptureChoice captureEnvChoice = captureChoice("", false, captureEnvText, !captureEnvText.empty());
  valid = valid && captureEnvChoice.preference == CapturePreference::Dda && std::string(captureEnvChoice.source) == "env";
  valid = valid && captureChoice("wgc", true, captureEnvText, true).preference == CapturePreference::Wgc;
  if (savedCaptureLength && savedCaptureLength < std::size(savedCapture))
    SetEnvironmentVariableW(L"ARC_POWER_CAPTURE", savedCapture);
  else SetEnvironmentVariableW(L"ARC_POWER_CAPTURE", nullptr);

  const CaptureDecision captureScaleAuto = decideCapture(CapturePreference::Auto, CaptureContext::ScaleWindow);
  valid = valid && captureScaleAuto.route == CaptureRoute::Wgc && !captureScaleAuto.fallback
      && std::string(captureScaleAuto.reason) == kCaptureReasonAutoScale;
  const CaptureDecision captureScaleWgc = decideCapture(CapturePreference::Wgc, CaptureContext::ScaleWindow);
  valid = valid && captureScaleWgc.route == CaptureRoute::Wgc && !captureScaleWgc.fallback;
  // Desktop Duplication is refused for SCALE: the resolver hands back window
  // capture, flags the request and says why. The warning text is pinned exactly.
  const CaptureDecision captureScaleDda = decideCapture(CapturePreference::Dda, CaptureContext::ScaleWindow);
  valid = valid && captureScaleDda.route == CaptureRoute::Wgc && captureScaleDda.fallback
      && captureScaleDda.requested == CapturePreference::Dda
      && std::string(captureScaleDda.reason) == kCaptureReasonScaleDdaRefused;
  const char* const scaleRefusal = captureRefusalWarning(captureScaleDda);
  valid = valid && scaleRefusal != nullptr
      && std::string(scaleRefusal) ==
          "CAPTURE requested=dda applied=wgc reason=scale-desktop-duplication-refused; "
          "Desktop Duplication is disabled for window scaling because it starves the game's "
          "presentation path and has reproduced a GPU crash on Intel Arc; window capture will be used instead";
  valid = valid && captureRefusalWarning(captureScaleAuto) == nullptr;
  // The legacy SET route is unchanged: dda is still the default and still honoured.
  const CaptureDecision captureSetDda = decideCapture(CapturePreference::Dda, CaptureContext::LegacySet);
  valid = valid && captureSetDda.route == CaptureRoute::Dda && !captureSetDda.fallback
      && std::string(captureSetDda.reason) == kCaptureReasonLegacyDefault
      && captureRefusalWarning(captureSetDda) == nullptr;
  const CaptureDecision captureSetAuto = decideCapture(CapturePreference::Auto, CaptureContext::LegacySet);
  valid = valid && captureSetAuto.route == CaptureRoute::Dda && !captureSetAuto.fallback
      && std::string(captureSetAuto.reason) == kCaptureReasonLegacyDefault;
  // The one unsupported combination: window capture has no legacy SET route.
  const CaptureDecision captureSetFallback = decideCapture(CapturePreference::Wgc, CaptureContext::LegacySet);
  valid = valid && captureSetFallback.route == CaptureRoute::Dda && captureSetFallback.fallback
      && captureSetFallback.requested == CapturePreference::Wgc
      && std::string(captureSetFallback.reason) == kCaptureReasonLegacyFallback;

  // Both --capture values are accepted and reported without a device: the flag
  // text goes through the same parser, choice and decision wmain uses.
  std::string reportedWgc, reportedDda;
  for (const wchar_t* flag : {L"--capture=wgc", L"--capture=dda"}) {
    std::wstring_view flagValue;
    std::string requested;
    if (probeValue(std::wstring_view(flag), L"--capture=", flagValue))
      requested.assign(flagValue.begin(), flagValue.end());
    const CaptureChoice cli = captureChoice(requested, true, "", false);
    const CaptureDecision decision = decideCapture(cli.preference, CaptureContext::ScaleWindow);
    const std::string line = presenterReportLine(PresenterPath::Flip, "flip-discard-hwnd", S_OK, decision);
    const std::string expected = requested == "dda"
        ? std::string(kPresenterFlipLine) + " capture=wgc captureRequested=dda"
              " captureReason=scale-desktop-duplication-refused"
        : std::string(kPresenterFlipLine) + " capture=wgc";
    valid = valid && cli.valid && line == expected;
    (requested == "dda" ? reportedDda : reportedWgc) = line;
  }
  valid = valid && !reportedWgc.empty() && !reportedDda.empty();

  valid = valid && presenterReportLine(PresenterPath::Flip, "", S_OK, captureScaleWgc)
      == std::string(kPresenterFlipLine) + " capture=wgc";
  valid = valid && presenterReportLine(PresenterPath::Legacy, kPresenterReasonCreate,
      static_cast<HRESULT>(0x887A0004L), captureScaleDda)
      == "INFO PRESENTER path=legacy-composition reason=flip-create-failed hr=0x887A0004"
         " capture=wgc captureRequested=dda captureReason=scale-desktop-duplication-refused";
  valid = valid && presenterReportLine(PresenterPath::Legacy, kPresenterReasonCreate,
      static_cast<HRESULT>(0x887A0004L), captureSetFallback)
      == "INFO PRESENTER path=legacy-composition reason=flip-create-failed hr=0x887A0004 capture=dda"
         " captureRequested=wgc captureReason=legacy-set-has-no-window-capture";

  // Overlay-only starts no capture, so its label is capture=none (never wgc).
  const CaptureDecision overlayNone{CaptureRoute::None, CapturePreference::Auto, kCaptureReasonRequested, false};
  valid = valid && std::string(captureRouteName(overlayNone.route)) == "none";
  valid = valid && presenterReportLine(PresenterPath::Legacy, kPresenterReasonAutoLegacy, S_OK, overlayNone)
      == "INFO PRESENTER path=legacy-composition reason=auto-legacy-default hr=0x00000000 capture=none";

  // An incompatible --capture request is rejected, not relabelled.
  const char* overlayWgc = probeCaptureRejection(true, false, CapturePreference::Wgc);
  const char* overlayDda = probeCaptureRejection(true, false, CapturePreference::Dda);
  const char* captureDda = probeCaptureRejection(false, true, CapturePreference::Dda);
  valid = valid && probeCaptureRejection(true, false, CapturePreference::Auto) == nullptr
      && probeCaptureRejection(false, true, CapturePreference::Auto) == nullptr
      && probeCaptureRejection(false, true, CapturePreference::Wgc) == nullptr
      && overlayWgc != nullptr && std::string(overlayWgc) == "capture-unavailable-overlay-only"
      && overlayDda != nullptr && std::string(overlayDda) == "capture-unavailable-overlay-only"
      && captureDda != nullptr && std::string(captureDda) == "capture-dda-not-supported-by-probe";

  // ------------------------------------------------ presenter tuning flags
  int latency = 0;
  valid = valid && parseFrameLatency("1", latency) && latency == 1;
  valid = valid && parseFrameLatency("2", latency) && latency == 2;
  valid = valid && !parseFrameLatency("0", latency) && !parseFrameLatency("3", latency)
      && !parseFrameLatency("", latency) && !parseFrameLatency("2 ", latency);
  const FrameLatencyChoice latencyDefaults = frameLatencyChoice("", false, "", false);
  valid = valid && latencyDefaults.valid && latencyDefaults.latency == 2
      && std::string(latencyDefaults.source) == "default";
  const FrameLatencyChoice latencyCliWins = frameLatencyChoice("1", true, "2", true);
  valid = valid && latencyCliWins.valid && latencyCliWins.latency == 1
      && std::string(latencyCliWins.source) == "cli";
  const FrameLatencyChoice latencyEnvOnly = frameLatencyChoice("", false, "1", true);
  valid = valid && latencyEnvOnly.valid && latencyEnvOnly.latency == 1
      && std::string(latencyEnvOnly.source) == "env";
  // An invalid value warns and falls back to the default; the env never wins
  // over a CLI value.
  const FrameLatencyChoice latencyBadCli = frameLatencyChoice("3", true, "1", true);
  valid = valid && !latencyBadCli.valid && latencyBadCli.latency == 2;
  const FrameLatencyChoice latencyBadEnv = frameLatencyChoice("", false, "3", true);
  valid = valid && !latencyBadEnv.valid && latencyBadEnv.latency == 2;
  valid = valid && std::string(frameLatencyWarningText(true)) == "--frame-latency expects 1|2; using the default 2"
      && std::string(frameLatencyWarningText(false)) == "ARC_POWER_FRAME_LATENCY expects 1|2; using the default 2";

  bool newestOnly = false;
  valid = valid && parseNewestOnly("0", newestOnly) && !newestOnly;
  valid = valid && parseNewestOnly("1", newestOnly) && newestOnly;
  valid = valid && !parseNewestOnly("2", newestOnly) && !parseNewestOnly("", newestOnly);
  const NewestOnlyChoice newestDefaults = newestOnlyChoice("", false, "", false);
  valid = valid && newestDefaults.valid && !newestDefaults.newestOnly
      && std::string(newestDefaults.source) == "default";
  const NewestOnlyChoice newestCliWins = newestOnlyChoice("1", true, "0", true);
  valid = valid && newestCliWins.valid && newestCliWins.newestOnly
      && std::string(newestCliWins.source) == "cli";
  const NewestOnlyChoice newestEnvOnly = newestOnlyChoice("", false, "1", true);
  valid = valid && newestEnvOnly.valid && newestEnvOnly.newestOnly
      && std::string(newestEnvOnly.source) == "env";
  const NewestOnlyChoice newestBadCli = newestOnlyChoice("2", true, "1", true);
  valid = valid && !newestBadCli.valid && !newestBadCli.newestOnly;
  const NewestOnlyChoice newestBadEnv = newestOnlyChoice("", false, "2", true);
  valid = valid && !newestBadEnv.valid && !newestBadEnv.newestOnly;
  valid = valid && std::string(newestOnlyWarningText(true)) == "--newest-only expects 0|1; using the default 0"
      && std::string(newestOnlyWarningText(false)) == "ARC_POWER_NEWEST_ONLY expects 0|1; using the default 0";

  // --present-cadence: both values accepted, defaults to source, invalid warns
  // and falls back, and the environment can never beat a CLI value.
  PresentCadence cadence = PresentCadence::Display;
  valid = valid && parsePresentCadence("source", cadence) && cadence == PresentCadence::Source;
  valid = valid && parsePresentCadence("display", cadence) && cadence == PresentCadence::Display;
  valid = valid && !parsePresentCadence("", cadence) && !parsePresentCadence("Display", cadence)
      && !parsePresentCadence("source ", cadence) && !parsePresentCadence("both", cadence);
  const PresentCadenceChoice cadenceDefaults = presentCadenceChoice("", false, "", false);
  valid = valid && cadenceDefaults.valid && cadenceDefaults.cadence == PresentCadence::Source
      && std::string(cadenceDefaults.source) == "default";
  const PresentCadenceChoice cadenceCliWins = presentCadenceChoice("display", true, "source", true);
  valid = valid && cadenceCliWins.valid && cadenceCliWins.cadence == PresentCadence::Display
      && std::string(cadenceCliWins.source) == "cli";
  const PresentCadenceChoice cadenceEnvOnly = presentCadenceChoice("", false, "display", true);
  valid = valid && cadenceEnvOnly.valid && cadenceEnvOnly.cadence == PresentCadence::Display
      && std::string(cadenceEnvOnly.source) == "env";
  const PresentCadenceChoice cadenceBadCli = presentCadenceChoice("both", true, "display", true);
  valid = valid && !cadenceBadCli.valid && cadenceBadCli.cadence == PresentCadence::Source;
  const PresentCadenceChoice cadenceBadEnv = presentCadenceChoice("", false, "both", true);
  valid = valid && !cadenceBadEnv.valid && cadenceBadEnv.cadence == PresentCadence::Source;
  valid = valid && std::string(presentCadenceWarningText(true))
          == "--present-cadence expects source|display; using the default source"
      && std::string(presentCadenceWarningText(false))
          == "ARC_POWER_PRESENT_CADENCE expects source|display; using the default source";
  valid = valid && std::string(presentCadenceName(PresentCadence::Source)) == "source"
      && std::string(presentCadenceName(PresentCadence::Display)) == "display";

  // The real environment reads are exercised and restored around the probe.
  wchar_t savedLatency[16]{};
  const DWORD savedLatencyLength = GetEnvironmentVariableW(L"ARC_POWER_FRAME_LATENCY", savedLatency,
      static_cast<DWORD>(std::size(savedLatency)));
  SetEnvironmentVariableW(L"ARC_POWER_FRAME_LATENCY", L"1");
  const std::string frameLatencyEnvText = frameLatencyEnvironmentValue();
  valid = valid && frameLatencyEnvText == "1";
  const FrameLatencyChoice frameLatencyEnvChoice = frameLatencyChoice("", false, frameLatencyEnvText, true);
  valid = valid && frameLatencyEnvChoice.latency == 1 && std::string(frameLatencyEnvChoice.source) == "env";
  valid = valid && frameLatencyChoice("2", true, frameLatencyEnvText, true).latency == 2;
  if (savedLatencyLength && savedLatencyLength < std::size(savedLatency))
    SetEnvironmentVariableW(L"ARC_POWER_FRAME_LATENCY", savedLatency);
  else SetEnvironmentVariableW(L"ARC_POWER_FRAME_LATENCY", nullptr);

  wchar_t savedNewest[16]{};
  const DWORD savedNewestLength = GetEnvironmentVariableW(L"ARC_POWER_NEWEST_ONLY", savedNewest,
      static_cast<DWORD>(std::size(savedNewest)));
  SetEnvironmentVariableW(L"ARC_POWER_NEWEST_ONLY", L"1");
  const std::string newestEnvText = newestOnlyEnvironmentValue();
  valid = valid && newestEnvText == "1";
  const NewestOnlyChoice newestEnvChoice = newestOnlyChoice("", false, newestEnvText, true);
  valid = valid && newestEnvChoice.newestOnly && std::string(newestEnvChoice.source) == "env";
  valid = valid && !newestOnlyChoice("0", true, newestEnvText, true).newestOnly;
  if (savedNewestLength && savedNewestLength < std::size(savedNewest))
    SetEnvironmentVariableW(L"ARC_POWER_NEWEST_ONLY", savedNewest);
  else SetEnvironmentVariableW(L"ARC_POWER_NEWEST_ONLY", nullptr);

  wchar_t savedCadence[16]{};
  const DWORD savedCadenceLength = GetEnvironmentVariableW(L"ARC_POWER_PRESENT_CADENCE", savedCadence,
      static_cast<DWORD>(std::size(savedCadence)));
  SetEnvironmentVariableW(L"ARC_POWER_PRESENT_CADENCE", L"display");
  const std::string cadenceEnvText = environmentText(L"ARC_POWER_PRESENT_CADENCE");
  valid = valid && cadenceEnvText == "display";
  const PresentCadenceChoice cadenceEnvChoice = presentCadenceChoice("", false, cadenceEnvText, !cadenceEnvText.empty());
  valid = valid && cadenceEnvChoice.cadence == PresentCadence::Display
      && std::string(cadenceEnvChoice.source) == "env";
  valid = valid && presentCadenceChoice("source", true, cadenceEnvText, true).cadence == PresentCadence::Source;
  if (savedCadenceLength && savedCadenceLength < std::size(savedCadence))
    SetEnvironmentVariableW(L"ARC_POWER_PRESENT_CADENCE", savedCadence);
  else SetEnvironmentVariableW(L"ARC_POWER_PRESENT_CADENCE", nullptr);

  // Each flag is reflected in the INFO PRESENTER line with the exact shape.
  const std::string legacyTunedBase = presenterReportLine(PresenterPath::Legacy,
      kPresenterReasonRequested, S_OK, captureScaleWgc);
  valid = valid && legacyTunedBase + presenterTuningSuffix(2, true, false, PresentCadence::Source)
      == "INFO PRESENTER path=legacy-composition reason=legacy-requested hr=0x00000000 capture=wgc latency=2 waitable=true newestOnly=0 cadence=source";
  valid = valid && legacyTunedBase + presenterTuningSuffix(1, true, false, PresentCadence::Source)
      == "INFO PRESENTER path=legacy-composition reason=legacy-requested hr=0x00000000 capture=wgc latency=1 waitable=true newestOnly=0 cadence=source";
  valid = valid && legacyTunedBase + presenterTuningSuffix(2, true, true, PresentCadence::Source)
      == "INFO PRESENTER path=legacy-composition reason=legacy-requested hr=0x00000000 capture=wgc latency=2 waitable=true newestOnly=1 cadence=source";
  // The cadence lever reports the resolved value on the same line, so the two
  // values are distinguishable from the log alone.
  valid = valid && legacyTunedBase + presenterTuningSuffix(2, true, false, PresentCadence::Display)
      == "INFO PRESENTER path=legacy-composition reason=legacy-requested hr=0x00000000 capture=wgc latency=2 waitable=true newestOnly=0 cadence=display";

  if (!valid) { error("presenter-selection probe failed"); return false; }
  std::cout << "presenter-selection-probe capture-wgc=" << reportedWgc << std::endl;
  std::cout << "presenter-selection-probe capture-dda=" << reportedDda << std::endl;
  std::cout << "presenter-selection-probe scale-dda-warning=" << scaleRefusal << std::endl;
  std::cout << "presenter-selection-probe PASS auto=legacy-default env-flip=rejected cli-flip=diagnostic-only"
      << " cli-over-env reporting=exact capture=cli-over-env unknown=warn+auto"
      << " fallback=legacy-set-reported scale-dda-refused"
      << " tuning=defaults(latency=2,newestOnly=0,cadence=source) cli-over-env cadence=cli-over-env warnings=exact"
      << std::endl;
  return true;
}

HWND matchingForeground(DWORD pid) {
  HWND foreground = GetForegroundWindow();
  if (!foreground) return nullptr;
  HWND root = GetAncestor(foreground, GA_ROOT);
  if (!root) root = foreground;
  DWORD actualPid{}; GetWindowThreadProcessId(root, &actualPid);
  if (actualPid != pid || !IsWindowVisible(root) || IsIconic(root)) return nullptr;
  return root;
}

bool processCreationMatches(DWORD pid, unsigned long long expectedCreation) {
  if (!pid || !expectedCreation) return false;
  HANDLE process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, FALSE, pid);
  if (!process) return false;
  FILETIME created{}, exited{}, kernel{}, user{};
  const bool read = GetProcessTimes(process, &created, &exited, &kernel, &user) != FALSE;
  const bool alive = WaitForSingleObject(process, 0) == WAIT_TIMEOUT;
  CloseHandle(process);
  const unsigned long long actual = (static_cast<unsigned long long>(created.dwHighDateTime) << 32) | created.dwLowDateTime;
  return read && alive && actual == expectedCreation;
}

bool sameProcessSession(DWORD pid) {
  DWORD targetSession{}, currentSession{};
  return ProcessIdToSessionId(pid, &targetSession) && ProcessIdToSessionId(GetCurrentProcessId(), &currentSession)
      && targetSession == currentSession;
}

RECT visibleBounds(HWND target) {
  RECT bounds{};
  HRESULT hr = DwmGetWindowAttribute(target, DWMWA_EXTENDED_FRAME_BOUNDS, &bounds, sizeof(bounds));
  if (FAILED(hr)) {
    if (!GetWindowRect(target, &bounds)) throw hresult_error(HRESULT_FROM_WIN32(GetLastError()), L"GetWindowRect failed");
  }
  return bounds;
}

RECT clientScreenBounds(HWND target) {
  RECT client{};
  if (!GetClientRect(target, &client)) throw hresult_error(HRESULT_FROM_WIN32(GetLastError()), L"GetClientRect failed");
  POINT topLeft{client.left, client.top}, bottomRight{client.right, client.bottom};
  if (!ClientToScreen(target, &topLeft) || !ClientToScreen(target, &bottomRight))
    throw hresult_error(HRESULT_FROM_WIN32(GetLastError()), L"ClientToScreen failed");
  return RECT{topLeft.x, topLeft.y, bottomRight.x, bottomRight.y};
}

bool resolveWindowCaptureClientCrop(HWND target, UINT frameWidth, UINT frameHeight,
    const RECT& clientBounds, UINT& sourceX, UINT& sourceY) {
  const LONG clientWidth = clientBounds.right - clientBounds.left;
  const LONG clientHeight = clientBounds.bottom - clientBounds.top;
  if (!target || clientWidth <= 0 || clientHeight <= 0) return false;
  const auto exactSize = [&](LONG width, LONG height) {
    return width > 0 && height > 0 && frameWidth == static_cast<UINT>(width) && frameHeight == static_cast<UINT>(height);
  };
  if (exactSize(clientWidth, clientHeight)) { sourceX = sourceY = 0; return true; }

  RECT windowBounds{};
  if (GetWindowRect(target, &windowBounds) && exactSize(windowBounds.right - windowBounds.left, windowBounds.bottom - windowBounds.top)) {
    const LONG x = clientBounds.left - windowBounds.left;
    const LONG y = clientBounds.top - windowBounds.top;
    if (x >= 0 && y >= 0 && x + clientWidth <= static_cast<LONG>(frameWidth) && y + clientHeight <= static_cast<LONG>(frameHeight)) {
      sourceX = static_cast<UINT>(x); sourceY = static_cast<UINT>(y); return true;
    }
  }

  RECT visibleBounds{};
  if (SUCCEEDED(DwmGetWindowAttribute(target, DWMWA_EXTENDED_FRAME_BOUNDS, &visibleBounds, sizeof(visibleBounds)))
      && exactSize(visibleBounds.right - visibleBounds.left, visibleBounds.bottom - visibleBounds.top)) {
    const LONG x = clientBounds.left - visibleBounds.left;
    const LONG y = clientBounds.top - visibleBounds.top;
    if (x >= 0 && y >= 0 && x + clientWidth <= static_cast<LONG>(frameWidth) && y + clientHeight <= static_cast<LONG>(frameHeight)) {
      sourceX = static_cast<UINT>(x); sourceY = static_cast<UINT>(y); return true;
    }
  }
  return false;
}

void ensureOverlayClass() {
  WNDCLASSW wc{}; wc.lpfnWndProc = overlayProc; wc.hCursor = LoadCursorW(nullptr, MAKEINTRESOURCEW(32512)); wc.hInstance = GetModuleHandleW(nullptr); wc.lpszClassName = kOverlayClass;
  if (!RegisterClassW(&wc) && GetLastError() != ERROR_CLASS_ALREADY_EXISTS)
    throw hresult_error(HRESULT_FROM_WIN32(GetLastError()), L"RegisterClassW failed");
}

// --------------------------------------------------------------- presenter probe
// Diagnostic mode (--probe-presenter) that separates the helper's two halves:
// capture+GPU (cell A) and presentation (cells B/C). It reuses Runtime and
// WindowCapture unchanged, runs for a fixed number of seconds, and never
// touches the stdin command protocol.

enum class ProbePresenter { None, CaptureOnly, OverlayOnly, Both };
enum class ProbeParse { NotRequested, Requested, Invalid };

struct ProbeOptions {
  ProbePresenter presenter{ProbePresenter::None};
  unsigned seconds{140};
  bool geometryOutput{false};
  bool patternAnimated{false};
  bool affinity{true};
  DWORD targetPid{};
};

constexpr int kProbeSharpness = 50;

ProbeParse parseProbeArguments(int argc, wchar_t** argv, ProbeOptions& options) {
  bool requested = false;
  for (int index = 1; index < argc; ++index) {
    const std::wstring_view argument(argv[index]);
    std::wstring_view value;
    unsigned long long number{};
    if (probeValue(argument, L"--probe-presenter=", value)) {
      requested = true;
      if (value == L"capture-only") options.presenter = ProbePresenter::CaptureOnly;
      else if (value == L"overlay-only") options.presenter = ProbePresenter::OverlayOnly;
      else if (value == L"both") options.presenter = ProbePresenter::Both;
      else { error("--probe-presenter expects capture-only|overlay-only|both"); return ProbeParse::Invalid; }
    } else if (probeValue(argument, L"--probe-seconds=", value)) {
      if (!parseUnsignedDecimal(std::string(value.begin(), value.end()), 86400, number) || number == 0) {
        error("--probe-seconds expects 1..86400"); return ProbeParse::Invalid;
      }
      options.seconds = static_cast<unsigned>(number);
    } else if (probeValue(argument, L"--probe-geometry=", value)) {
      if (value == L"client") options.geometryOutput = false;
      else if (value == L"output") options.geometryOutput = true;
      else { error("--probe-geometry expects client|output"); return ProbeParse::Invalid; }
    } else if (probeValue(argument, L"--probe-pattern=", value)) {
      if (value == L"static") options.patternAnimated = false;
      else if (value == L"animated") options.patternAnimated = true;
      else { error("--probe-pattern expects static|animated"); return ProbeParse::Invalid; }
    } else if (probeValue(argument, L"--probe-affinity=", value)) {
      if (value == L"on") options.affinity = true;
      else if (value == L"off") options.affinity = false;
      else { error("--probe-affinity expects on|off"); return ProbeParse::Invalid; }
    } else if (probeValue(argument, L"--target-pid=", value)) {
      if (!parseUnsignedDecimal(std::string(value.begin(), value.end()), MAXDWORD, number) || number == 0) {
        error("--target-pid expects a nonzero decimal process id"); return ProbeParse::Invalid;
      }
      options.targetPid = static_cast<DWORD>(number);
    }
  }
  if (!requested) return ProbeParse::NotRequested;
  if (options.targetPid == 0) { error("--probe-presenter requires --target-pid=<decimal-pid>"); return ProbeParse::Invalid; }
  return ProbeParse::Requested;
}

BOOL WINAPI probeControlHandler(DWORD type) {
  if (type == CTRL_C_EVENT || type == CTRL_BREAK_EVENT || type == CTRL_CLOSE_EVENT) {
    g_stop.store(true);
    return TRUE;
  }
  return FALSE;
}

struct ProbeTargetSearch { DWORD pid{}; HWND best{}; long long area{}; };

BOOL CALLBACK probeTargetWindowCallback(HWND window, LPARAM context) {
  auto& search = *reinterpret_cast<ProbeTargetSearch*>(context);
  DWORD pid{};
  GetWindowThreadProcessId(window, &pid);
  if (pid != search.pid) return TRUE;
  if (!IsWindowVisible(window) || IsIconic(window)) return TRUE;
  if (GetWindow(window, GW_OWNER)) return TRUE;
  if (GetWindowLongPtrW(window, GWL_EXSTYLE) & WS_EX_TOOLWINDOW) return TRUE;
  RECT bounds{};
  if (!GetWindowRect(window, &bounds)) return TRUE;
  const long long area = static_cast<long long>(bounds.right - bounds.left) * static_cast<long long>(bounds.bottom - bounds.top);
  if (area > search.area) { search.area = area; search.best = window; }
  return TRUE;
}

HWND probeTargetWindow(DWORD pid) {
  if (!pid) return nullptr;
  const HWND foreground = matchingForeground(pid);
  if (foreground) return foreground;
  ProbeTargetSearch search; search.pid = pid;
  EnumWindows(probeTargetWindowCallback, reinterpret_cast<LPARAM>(&search));
  return search.best;
}

// Synthetic overlay content for the overlay-only cell: no capture, but a real
// GPU pass and a real present of the same layered composed surface.
class SyntheticOverlaySource {
 public:
  bool create(ID3D11Device* device, ID3D11DeviceContext* context, UINT width, UINT height) {
    if (!device || !context || !width || !height) return false;
    context_ = context; width_ = width; height_ = height;
    D3D11_TEXTURE2D_DESC desc{};
    desc.Width = width; desc.Height = height; desc.MipLevels = 1; desc.ArraySize = 1;
    desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM; desc.SampleDesc.Count = 1;
    desc.Usage = D3D11_USAGE_DYNAMIC; desc.BindFlags = D3D11_BIND_SHADER_RESOURCE;
    desc.CPUAccessFlags = D3D11_CPU_ACCESS_WRITE;
    if (FAILED(device->CreateTexture2D(&desc, nullptr, &texture_))) return false;
    if (FAILED(device->CreateShaderResourceView(texture_.Get(), nullptr, &srv_))) return false;
    return fill(0);
  }
  ID3D11Texture2D* texture() const { return texture_.Get(); }
  ID3D11ShaderResourceView* srv() const { return srv_.Get(); }
  bool fill(unsigned phase) {
    if (!context_ || !texture_) return false;
    D3D11_MAPPED_SUBRESOURCE mapped{};
    if (FAILED(context_->Map(texture_.Get(), 0, D3D11_MAP_WRITE_DISCARD, 0, &mapped))) return false;
    auto* rows = static_cast<unsigned char*>(mapped.pData);
    for (UINT y = 0; y < height_; ++y) {
      auto* pixel = reinterpret_cast<unsigned*>(rows + static_cast<size_t>(y) * mapped.RowPitch);
      for (UINT x = 0; x < width_; ++x) {
        const unsigned band = ((x + phase) % 96u) < 48u ? 0x60u : 0x00u;
        const unsigned red = (x * 255u) / width_;
        const unsigned green = (y * 255u) / height_;
        pixel[x] = 0xFF000000u | (red << 16) | (green << 8) | band;  // BGRA
      }
    }
    context_->Unmap(texture_.Get(), 0);
    return true;
  }
 private:
  ComPtr<ID3D11Texture2D> texture_;
  ComPtr<ID3D11ShaderResourceView> srv_;
  ID3D11DeviceContext* context_{};
  UINT width_{}, height_{};
};

bool runPresenterProbe(const ProbeOptions& options) {
  const bool overlayOnly = options.presenter == ProbePresenter::OverlayOnly;
  const bool captureOnly = options.presenter == ProbePresenter::CaptureOnly;
  const bool captureMode = !overlayOnly;  // capture-only and both capture frames
  const char* modeName = captureOnly ? "capture-only" : overlayOnly ? "overlay-only" : "both";
  const char* cellName = captureOnly ? "A" : overlayOnly ? (options.affinity ? "B" : "C") : "both";
  const char* geometryName = options.geometryOutput ? "output" : "client";
  const char* patternName = options.patternAnimated ? "animated" : "static";
  const char* affinityName = options.affinity ? "on" : "off";

  // A mode may only run when it can honour the requested capture route. Do not
  // relabel an incompatible request: reject it and mark the cell invalid.
  const char* invalidReason = probeCaptureRejection(overlayOnly, captureMode, g_capturePreference);
  if (invalidReason) {
    error(std::string("PROBE cell=") + cellName + " invalid=1 reason=" + invalidReason
        + " capturePreference=" + capturePreferenceName(g_capturePreference)
        + " mode=" + modeName + "; this cell cannot honour the capture request");
    statusLine(std::string("INFO PROBE cell=") + cellName + " complete=0 invalid=1 reason=" + invalidReason
        + " capturePreference=" + capturePreferenceName(g_capturePreference) + " mode=" + modeName);
    return false;
  }

  const CaptureRoute captureRoute = captureMode ? CaptureRoute::Wgc : CaptureRoute::None;
  ensureOverlayClass();
  SetConsoleCtrlHandler(probeControlHandler, TRUE);
  statusLine(std::string("INFO PROBE presenterPreference=") + (g_presenterPreference == PresenterPreference::Auto ? "auto"
      : g_presenterPreference == PresenterPreference::Flip ? "flip" : "legacy")
      + " capturePreference=" + capturePreferenceName(g_capturePreference)
      + " capture=" + captureRouteName(captureRoute));
  statusLine(std::string("INFO PROBE cell=") + cellName + " seconds=" + std::to_string(options.seconds)
      + " affinity=" + affinityName + " geometry=" + geometryName + " mode=" + modeName
      + " pattern=" + patternName + " capture=" + captureRouteName(captureRoute)
      + " targetPid=" + std::to_string(options.targetPid) + " start=1");

  Runtime runtime;
  runtime.captureDecision = CaptureDecision{captureRoute,
      captureMode ? CapturePreference::Wgc : CapturePreference::Auto, kCaptureReasonRequested, false};
  runtime.probeActive = true;
  runtime.probeAffinityEnabled = options.affinity;
  runtime.probeNoPresent = captureOnly;
  runtime.probeSuppressShow = captureOnly;

  const HANDLE createdEvent = CreateEventW(nullptr, TRUE, FALSE, nullptr);
  if (!createdEvent) throw hresult_error(HRESULT_FROM_WIN32(GetLastError()), L"Create probe frame event failed");
  struct ProbeEvent { HANDLE handle; ~ProbeEvent() { if (handle) CloseHandle(handle); } } frameEvent{createdEvent};
  WindowCapture windowCapture;

  const HWND target = probeTargetWindow(options.targetPid);
  if (!target)
    throw hresult_error(E_INVALIDARG, L"--target-pid has no visible top-level window in this session; start the game window first");
  const RECT clientBounds = clientScreenBounds(target);
  if (clientBounds.right <= clientBounds.left || clientBounds.bottom <= clientBounds.top)
    throw hresult_error(E_INVALIDARG, L"--target-pid window has an empty client area");

  runtime.initializeDevice(target, false);
  const RECT overlayBounds = options.geometryOutput ? runtime.outputBounds : clientBounds;
  runtime.createOverlay(overlayBounds, target, false, true);
  runtime.asrMode = false;
  runtime.viewport = RECT{0, 0, static_cast<LONG>(runtime.width), static_cast<LONG>(runtime.height)};

  SyntheticOverlaySource synthetic;
  if (overlayOnly) {
    constexpr UINT kSyntheticWidth = 320, kSyntheticHeight = 180;
    if (!synthetic.create(runtime.device.Get(), runtime.context.Get(), kSyntheticWidth, kSyntheticHeight))
      throw hresult_error(E_FAIL, L"Create synthetic overlay source failed");
    runtime.cropTexture = synthetic.texture();
    runtime.cropSrv = synthetic.srv();
    runtime.sourceWidth = kSyntheticWidth; runtime.sourceHeight = kSyntheticHeight;
    runtime.cropFormat = DXGI_FORMAT_B8G8R8A8_UNORM;
  } else if (!windowCapture.start(target, runtime.device.Get(), createdEvent, statusLine)) {
    throw hresult_error(E_FAIL, L"Windows.Graphics.Capture could not start for --target-pid");
  }

  DWORD appliedAffinity{};
  const bool affinityReadable = GetWindowDisplayAffinity(runtime.overlay, &appliedAffinity) != FALSE;
  statusLine(std::string("INFO PROBE_WINDOW cell=") + cellName
      + " visible=" + (IsWindowVisible(runtime.overlay) ? "1" : "0")
      + " affinityApplied=" + affinityName
      + " affinityReadback=" + (affinityReadable ? std::to_string(static_cast<unsigned long>(appliedAffinity)) : std::string("unreadable"))
      + " width=" + std::to_string(runtime.width) + " height=" + std::to_string(runtime.height)
      + " presenterPath=" + (runtime.flipPresenter() ? "flip-discard-hwnd" : "legacy-composition"));

  const auto started = std::chrono::steady_clock::now();
  const auto deadline = started + std::chrono::seconds(options.seconds);
  unsigned long long renders = 0;
  unsigned long long capturedFrames = 0;
  unsigned phase = 0;
  bool geometryRejected = false;
  while (!g_stop.load() && std::chrono::steady_clock::now() < deadline) {
    pumpMessages();
    try {
      if (overlayOnly) {
        // Paced only by the composition waitable: no capture, no source arrival.
        if (!runtime.admitCapturedFrame(16)) { pumpMessages(); continue; }
        if (options.patternAnimated) synthetic.fill(++phase);
        ++renders;
        const bool presented = runtime.render(runtime.cropTexture.Get(), runtime.sourceWidth,
            runtime.sourceHeight, kProbeSharpness);
        if (presented) { runtime.showOverlay(); pumpMessages(); }
        continue;
      }
      if (!runtime.frameAdmitted && !runtime.admitCapturedFrame(16)) { pumpMessages(); continue; }
      ResetEvent(createdEvent);
      // --newest-only=1 drains every queued capture and keeps only the newest;
      // each replaced frame is counted as superseded, never as abandoned. The
      // default keeps the historical bounded drain (newest of at most two).
      // Display cadence also never queues more than one pending render, so it
      // always drains to the newest capture and counts the replaced ones.
      const bool newestDrain = g_newestOnly || runtime.displayCadence();
      WindowCapture::Frame frame = newestDrain
          ? windowCapture.nextNewestFrame(runtime.device.Get(), runtime.presentPacing.superseded)
          : windowCapture.nextFrame(runtime.device.Get());
      const CadenceAction action = cadenceAction(
          runtime.displayCadence() ? PresentCadence::Display : PresentCadence::Source,
          frame.texture && frame.width && frame.height, runtime.hasRenderedContent);
      if (!frame.texture || !frame.width || !frame.height) {
        if (action == CadenceAction::PresentDuplicate && runtime.frameAdmitted) {
          // Display tick without a new capture: re-present the image already on
          // screen, never re-run the shader, never count a discard.
          if (runtime.presentOverlay()) {
            ++runtime.presentPacing.duplicatePresents;
            runtime.showOverlay();
          }
          pumpMessages();
          continue;
        }
        MsgWaitForMultipleObjectsEx(1, &createdEvent, 16, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        pumpMessages();
        continue;
      }
      const RECT currentBounds = clientScreenBounds(target);
      const LONG cropWidth = currentBounds.right - currentBounds.left;
      const LONG cropHeight = currentBounds.bottom - currentBounds.top;
      UINT sourceX = 0, sourceY = 0;
      if (cropWidth <= 0 || cropHeight <= 0
          || !resolveWindowCaptureClientCrop(target, frame.width, frame.height, currentBounds, sourceX, sourceY)) {
        if (!geometryRejected) warning("probe frame geometry does not match the --target-pid client area; skipping misaligned frames");
        geometryRejected = true;
        frame.close();
        messageAwareDelay(50);
        continue;
      }
      geometryRejected = false;
      ++capturedFrames;
      ++renders;
      const bool presented = runtime.renderCapturedWindow(frame.texture.Get(), sourceX, sourceY,
          static_cast<UINT>(cropWidth), static_cast<UINT>(cropHeight), false, kProbeSharpness);
      frame.close();
      if (presented) runtime.showOverlay();
    } catch (const hresult_error& e) {
      warning("probe frame failed (HRESULT " + std::to_string(static_cast<unsigned long>(e.code().value)) + "): " + to_string(e.message()));
      messageAwareDelay(100);
    }
  }

  const double elapsedSeconds = std::chrono::duration<double>(std::chrono::steady_clock::now() - started).count();
  statusLine(std::string("INFO PROBE_WINDOW cell=") + cellName
      + " visible=" + (IsWindowVisible(runtime.overlay) ? "1" : "0")
      + " everShown=" + (runtime.overlayVisible ? "1" : "0")
      + " affinityApplied=" + affinityName + " at=exit");
  // Count a still-pending frame as a discard before reporting so teardown can
  // never hide one. destroyOverlay then sees the cleared state.
  runtime.discardPendingFrame();
  const bool cancelled = g_stop.load();
  // Completion requires mode-appropriate work: capture cells need captured
  // frames, overlay cells need presents. "both" needs both halves.
  const bool modeWork = captureOnly ? capturedFrames > 0
      : overlayOnly ? runtime.capturePresents > 0
      : capturedFrames > 0 && runtime.capturePresents > 0;
  const bool complete = !cancelled && modeWork;
  const unsigned long long presents = runtime.capturePresents;
  const unsigned long long abandoned = runtime.presentPacing.abandoned;
  const unsigned long long stillDrawing = runtime.presentPacing.stillDrawing;
  const unsigned long long failures = runtime.presentPacing.failures;
  const unsigned long long occluded = runtime.presentPacing.occluded;
  const unsigned softwareAdmissionDepthMax = runtime.presentPacing.admissionDepthMax;
  runtime.probePresentedFps = elapsedSeconds > 0 ? static_cast<double>(presents) / elapsedSeconds : 0.0;
  windowCapture.stop();
  statusLine(std::string("INFO PROBE cell=") + cellName + " complete=" + (complete ? "1" : "0")
      + " cancelled=" + (cancelled ? "1" : "0") + " modeWork=" + (modeWork ? "1" : "0")
      + " elapsedSeconds=" + formatFixed(elapsedSeconds, 2)
      + " capturedFrames=" + std::to_string(capturedFrames)
      + " renders=" + std::to_string(renders) + " presents=" + std::to_string(presents)
      + " abandoned=" + std::to_string(abandoned) + " presentStillDrawing=" + std::to_string(stillDrawing)
      + " presentFailures=" + std::to_string(failures) + " presentOccluded=" + std::to_string(occluded)
      + " superseded=" + std::to_string(runtime.presentPacing.superseded)
      + " duplicatePresents=" + std::to_string(runtime.presentPacing.duplicatePresents)
      + " presentedFps=" + formatFixed(runtime.probePresentedFps, 2)
      + " softwareAdmissionDepthMax=" + std::to_string(softwareAdmissionDepthMax)
      + " cadence=" + presentCadenceName(g_presentCadence));
  if (!complete)
    warning(std::string("PROBE cell=") + cellName + " incomplete: cancelled=" + (cancelled ? "1" : "0")
        + " modeWork=" + (modeWork ? "1" : "0") + "; complete=0");
  runtime.destroyOverlay();
  return complete;
}

void run(bool readCommandInput = true) {
  Runtime runtime;
  runtime.ddaCadenceEnabled = environmentFlagEnabled(L"ARC_POWER_DDA_CADENCE");
  // The capture override is resolved once per run, per product route. SCALE is
  // window capture only: decideCapture refuses dda for it. The legacy SET route
  // is desktop-scoped by contract and keeps Desktop Duplication.
  const CaptureDecision scaleCapture = decideCapture(g_capturePreference, CaptureContext::ScaleWindow);
  const CaptureDecision legacyCapture = decideCapture(g_capturePreference, CaptureContext::LegacySet);
  const char* const scaleCaptureRefusal = captureRefusalWarning(scaleCapture);
  bool scaleCaptureRefusalReported = false;
  bool legacyCaptureFallbackReported = false;
  ThumbnailAsrRuntime thumbnailAsr;
  WindowCapture windowCapture;
  HANDLE captureFrameEvent = CreateEventW(nullptr, TRUE, FALSE, nullptr);
  if (!captureFrameEvent) throw hresult_error(HRESULT_FROM_WIN32(GetLastError()), L"Create window-capture frame event failed");
  ensureOverlayClass();
  statusLine("READY screen-sharpen-v1");
  if (readCommandInput) {
    std::thread inputThread(readCommands);
    inputThread.detach();
  }
  Command command{};
  unsigned long long seenRevision = 0;
  HWND activeWindow = nullptr;
  bool activeAnnounced = false;
  bool asrGraphicsReset = false;
  bool asrFillCoverReported = false;
  bool captureGeometryRejected = false;
  auto nextForegroundCheck = std::chrono::steady_clock::time_point::min();
  RECT lastBounds{};
  RECT validatedClientBounds{};
  bool hasValidatedClientBounds = false;

  auto hideOverlay = [&]() {
    hasValidatedClientBounds = false;
    g_cursorTransform.stop();
    runtime.destroyOverlay();
    if (activeAnnounced) { statusLine("IDLE"); activeAnnounced = false; }
  };
  auto resetActive = [&]() {
    windowCapture.stop();
    hideOverlay(); activeWindow = nullptr;
  };

  try {
    while (!g_stop.load()) {
      pumpMessages();
      Command incoming = currentCommand();
      if (incoming.revision != seenRevision) { command = incoming; seenRevision = incoming.revision; resetActive(); thumbnailAsr.reset(); asrGraphicsReset = false; captureGeometryRejected = false; ResetEvent(captureFrameEvent); }
      if ((!command.asr && command.percent <= 0) || command.pid == 0) { resetActive(); thumbnailAsr.reset(); runtime.resetGraphics(); lastBounds = {}; messageAwareDelay(40); continue; }

      // A SCALE command that asked for Desktop Duplication is refused by the
      // resolver above; say so once, visibly, before window capture runs.
      if (command.scale && scaleCaptureRefusal && !scaleCaptureRefusalReported) {
        scaleCaptureRefusalReported = true;
        warning(scaleCaptureRefusal);
      }

      // Capture route for SCALE: always window capture. decideCapture refuses
      // Desktop Duplication for SCALE, so this branch owns every SCALE command.
      if (command.scale && scaleCapture.route == CaptureRoute::Wgc) {
        try {
          runtime.captureDecision = scaleCapture;
          if (!processCreationMatches(command.pid, command.expectedCreation) || !sameProcessSession(command.pid)) {
            resetActive(); runtime.resetGraphics(); lastBounds = {};
            warning("window scaling target identity ended or changed; waiting for a fresh target selection");
            messageAwareDelay(200); continue;
          }
          HWND foreground = matchingForeground(command.pid);
          if (!foreground) {
            windowCapture.stop();
            hideOverlay(); activeWindow = nullptr;
            messageAwareDelay(40); continue;
          }
          if (foreground != activeWindow || !runtime.usesMonitor(foreground)) {
            windowCapture.stop();
            hideOverlay(); runtime.resetGraphics(); lastBounds = {};
            captureGeometryRejected = false;
            activeWindow = foreground;
            runtime.initializeDevice(foreground, false);
            statusLine("INFO Windows.Graphics.Capture active for selected window; output composition is window-scoped");
          }
          const RECT clientBounds = clientScreenBounds(activeWindow);
          const LONG outputWidth = runtime.outputBounds.right - runtime.outputBounds.left;
          const LONG outputHeight = runtime.outputBounds.bottom - runtime.outputBounds.top;
          const LONG sourceWidth = clientBounds.right - clientBounds.left;
          const LONG sourceHeight = clientBounds.bottom - clientBounds.top;
          RECT clipped{
            (std::max)(clientBounds.left, runtime.outputBounds.left), (std::max)(clientBounds.top, runtime.outputBounds.top),
            (std::min)(clientBounds.right, runtime.outputBounds.right), (std::min)(clientBounds.bottom, runtime.outputBounds.bottom)
          };
          if (sourceWidth <= 0 || sourceHeight <= 0 || clipped.right <= clipped.left || clipped.bottom <= clipped.top
              || !rectEqual(clipped, clientBounds)) {
            windowCapture.stop(); hideOverlay(); lastBounds = {};
            warning("selected window must be fully visible on one display");
            messageAwareDelay(150); continue;
          }
          if (command.asr && (sourceWidth >= outputWidth || sourceHeight >= outputHeight)) {
            windowCapture.stop(); hideOverlay(); lastBounds = {};
            warning("upscaling requires a window smaller than the output display");
            messageAwareDelay(150); continue;
          }
          const RECT overlayBounds = command.asr ? runtime.outputBounds : clientBounds;
          // Stop presenting old geometry immediately, but wait for a valid capture
          // frame before creating a replacement overlay.
          if (runtime.overlay && (!rectEqual(overlayBounds, lastBounds) || runtime.asrMode != command.asr
              || (hasValidatedClientBounds && !rectEqual(clientBounds, validatedClientBounds)))) {
            hideOverlay(); lastBounds = {};
          }
          if (!windowCapture.active()) {
            if (!windowCapture.start(activeWindow, runtime.device.Get(), captureFrameEvent, statusLine))
              throw hresult_error(E_FAIL, L"Windows.Graphics.Capture could not start for the selected window");
            ResetEvent(captureFrameEvent);
          }
          if (runtime.overlay && !runtime.frameAdmitted) {
            runtime.admitCapturedFrame(16);
            // Recheck command, foreground, identity and geometry after waiting.
            // No WGC frame is checked out while the output queue is occupied.
            continue;
          }
          ResetEvent(captureFrameEvent);
          // A busy Present did not consume our admission or backbuffer. Retry
          // that image before submitting any more GPU work; drain to the latest
          // capture only after it is accepted. Otherwise high-rate captures can
          // repeatedly run both shaders while the output remains backpressured.
          WindowCapture::Frame frame;
          if (!runtime.presentationPending) {
            // See the probe loop: newest-only drains and counts superseded
            // frames before any shader pass touches the surface. Display
            // cadence never queues more than one pending render, so it always
            // drains to the newest capture and counts every replaced frame.
            frame = (g_newestOnly || runtime.displayCadence())
                ? windowCapture.nextNewestFrame(runtime.device.Get(), runtime.presentPacing.superseded)
                : windowCapture.nextFrame(runtime.device.Get());
          }
          // One decision for the whole iteration: render a real capture, retry
          // a rejected present, or (display cadence only) re-present the image
          // already on screen without running the shader again.
          const CadenceAction action = cadenceAction(
              runtime.displayCadence() ? PresentCadence::Display : PresentCadence::Source,
              frame.texture && frame.width && frame.height, runtime.hasRenderedContent);
          bool presented = false;
          if (frame.texture && frame.width && frame.height) {
            UINT sourceX = 0, sourceY = 0;
            if (!resolveWindowCaptureClientCrop(activeWindow, frame.width, frame.height, clientBounds, sourceX, sourceY)) {
              if (!captureGeometryRejected) warning("Windows.Graphics.Capture frame geometry does not match the selected window client area; refusing to scale a misaligned image");
              captureGeometryRejected = true;
              hideOverlay(); lastBounds = {};
              frame.close();
              messageAwareDelay(100);
              continue;
            }
            captureGeometryRejected = false;
            if (!runtime.overlay || !rectEqual(overlayBounds, lastBounds) || runtime.asrMode != command.asr) {
              hideOverlay();
              runtime.createOverlay(overlayBounds, activeWindow, command.asr, true);
              runtime.asrMode = command.asr;
              lastBounds = overlayBounds;
            }
            // The first frame also needs admission, but never retain its WGC
            // surface across a wait. The next iteration acquires a fresh frame.
            if (!runtime.admitCapturedFrame(0)) continue;
            if (command.asr) {
              // The same fill function the thumbnail route uses. The GPU
              // presenter draws through a viewport and cannot crop a negative
              // origin, so cover keeps fit geometry here and says so once.
              if (g_asrFill == ThumbnailFill::Cover && !asrFillCoverReported) {
                asrFillCoverReported = true;
                warning("--asr-fill=cover is only exact on the DWM thumbnail route; window capture keeps fit geometry");
              }
              const ThumbnailPointerMap asrMap = ThumbnailPointerMap::fill(gpuAsrFill(), runtime.outputBounds, clientBounds);
              runtime.viewport = outputLocalRect(asrMap.image, runtime.outputBounds);
              // The transformed physical pointer resides inside the original
              // source window, which can lie outside the enlarged image.
              runtime.setOverlayHitRegion(outputLocalRect(asrMap.hitRegion(), runtime.outputBounds));
              g_mouse.game = activeWindow; g_mouse.gamePid = command.pid; g_mouse.viewport = asrMap.image;
              g_mouse.sourceWidth = static_cast<UINT>(sourceWidth); g_mouse.sourceHeight = static_cast<UINT>(sourceHeight);
              if (g_cursorTransform.active() && !g_cursorTransform.matches(runtime.overlay, activeWindow, command.pid, clientBounds, g_mouse.viewport)) {
                g_cursorTransform.stop();
              }
            } else {
              runtime.viewport = RECT{0, 0, static_cast<LONG>(runtime.width), static_cast<LONG>(runtime.height)};
              g_mouse.game = nullptr; g_mouse.gamePid = 0; g_mouse.viewport = {}; g_mouse.sourceWidth = g_mouse.sourceHeight = 0;
            }
            validatedClientBounds = clientBounds;
            hasValidatedClientBounds = true;
            const auto beforeRender = runtime.captureStatsEnabled ? Runtime::qpc() : 0;
            presented = runtime.renderCapturedWindow(frame.texture.Get(), sourceX, sourceY,
                static_cast<UINT>(sourceWidth), static_cast<UINT>(sourceHeight), command.asr, command.percent);
            if (runtime.captureStatsEnabled) runtime.recordCaptureTiming(frame.timestamp100ns, beforeRender, Runtime::qpc());
            frame.close();
          } else if (runtime.presentationPending) {
            // Retry only a rejected present, never a previously displayed frame.
            ++runtime.captureRetries;
            presented = runtime.presentOverlay();
          } else if (action == CadenceAction::PresentDuplicate && runtime.frameAdmitted) {
            // Display tick with no new capture: re-present the already-sharpened
            // texture. No copy, no shader pass, no admission beyond the slot the
            // waitable just granted. The image was admitted and presented once
            // already, so this is never an abandoned or superseded frame.
            presented = runtime.presentOverlay();
            if (presented) ++runtime.presentPacing.duplicatePresents;
          }
          if (presented) {
              const bool needsCursorArm = command.asr && !g_cursorTransform.active();
              if (needsCursorArm && !g_cursorTransform.captureCursor()) {
                warning("could not capture the game cursor; stopping the selected window overlay");
                hideOverlay(); messageAwareDelay(500); continue;
              }
              runtime.showOverlay();
              if (needsCursorArm &&
                  !g_cursorTransform.arm(runtime.overlay, activeWindow, command.pid, clientBounds, g_mouse.viewport)) {
                warning("scaled cursor transform could not start; stopping the selected window overlay");
                hideOverlay(); messageAwareDelay(500); continue;
              }
            if (!activeAnnounced && runtime.overlayVisible) {
              statusLine("ACTIVE " + std::to_string(command.pid) + " SCALE"); activeAnnounced = true;
            }
          } else if (!frame.texture) {
            MsgWaitForMultipleObjectsEx(1, &captureFrameEvent, runtime.presentationPending ? 2 : 16,
                QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            pumpMessages();
          }
        } catch (const hresult_error& e) {
          warning("window capture/scaling failed (HRESULT " + std::to_string(static_cast<unsigned long>(e.code().value)) + "): " + to_string(e.message()));
          windowCapture.stop(); hideOverlay(); runtime.resetGraphics(); activeWindow = nullptr; lastBounds = {};
          messageAwareDelay(500);
        }
        continue;
      }

      // The DWM thumbnail route must remain ahead of every D3D/DDA setup call.
      // It does not share the legacy overlay's window procedure or mouse state.
      // SCALE is excluded because it always uses window capture, never DDA or
      // the DWM thumbnail route.
      if (command.asr && !command.scale) {
        if (!asrGraphicsReset) { runtime.resetGraphics(); lastBounds = {}; asrGraphicsReset = true; }
        thumbnailAsr.setFillMode(g_asrFill);
        bool thumbnailActive = thumbnailAsr.tick(command.pid, command.revision, command.expectedCreation);
        // The game polls its own absolute cursor, so the pointer must sit where
        // this route's messages say it does. That is routing, not drawing: the
        // warp is armed for as long as the block is active, whether or not the
        // game's WM_SETCURSOR answer asks for a pointer. Only the sprite follows
        // that answer, so a FALSE game keeps mapped, warped, forwarded input.
        auto keepWarped = [&]() -> bool {
          if (!thumbnailActive) return false;
          const auto& map = thumbnailAsr.map();
          const bool sprite = thumbnailAsr.sprite();
          const HCURSOR shape = sprite ? thumbnailAsr.gameCursor() : nullptr;
          // A frame that draws a sprite always carries a drawable shape; this is
          // the guard that keeps a shape-less frame from asking for one.
          if (sprite && !shape) return false;
          const bool armed = g_cursorTransform.active() && g_cursorTransform.matches(thumbnailAsr.host(),
              thumbnailAsr.gameWindow(), command.pid, thumbnailAsr.clientRect(), map.image, map.visible);
          if (!armed) {
            g_cursorTransform.stop();
            const bool captured = sprite ? g_cursorTransform.captureCursor(shape)
                : g_cursorTransform.captureCursorWithoutShape();
            if (!captured) {
              warning("could not capture the game cursor; stopping the thumbnail block");
              thumbnailAsr.reset();
              thumbnailActive = false;
              return false;
            }
            if (!g_cursorTransform.arm(thumbnailAsr.host(), thumbnailAsr.gameWindow(), command.pid,
                    thumbnailAsr.clientRect(), map.image, map.visible)) {
              warning("scaled cursor transform could not start; stopping the thumbnail block");
              thumbnailAsr.reset();
              thumbnailActive = false;
              return false;
            }
          }
          // The sprite is a drawing of the game's shape: empty while the game
          // wants no pointer, and it never interrupts the warp above.
          if (!g_cursorTransform.drawSprite(shape, sprite)) {
            warning("scaled cursor sprite could not be drawn; stopping the thumbnail block");
            thumbnailAsr.reset();
            thumbnailActive = false;
            return false;
          }
          return true;
        };
        const bool warped = keepWarped();
        thumbnailAsr.setWarpedPointer(warped);
        if (!warped && g_cursorTransform.active()) g_cursorTransform.stop();
        if (thumbnailActive) {
          if (!activeAnnounced) { statusLine("ACTIVE " + std::to_string(command.pid) + " ASR"); activeAnnounced = true; }
          messageAwareDelay(10);
        } else {
          if (activeAnnounced) { statusLine("IDLE"); activeAnnounced = false; }
          messageAwareDelay(20);
        }
        continue;
      }
      asrGraphicsReset = false;

      auto now = std::chrono::steady_clock::now();
      if (now >= nextForegroundCheck) {
        nextForegroundCheck = now + std::chrono::milliseconds(100);
        HWND foreground = matchingForeground(command.pid);
        if (foreground != activeWindow) { resetActive(); activeWindow = foreground; }
      }
      if (!activeWindow) {
        hideOverlay();
        runtime.resetGraphics(); lastBounds = {};
        messageAwareDelay(100); continue;
      }
      try {
        // decideCapture never selects Desktop Duplication for SCALE, so a SCALE
        // command here means the resolver invariant is broken; it is no longer
        // a supported route. SET and ASR keep the legacy desktop route.
        const bool windowScale = command.scale;
        runtime.captureDecision = windowScale ? scaleCapture : legacyCapture;
        if (!windowScale && legacyCapture.fallback && !legacyCaptureFallbackReported) {
          legacyCaptureFallbackReported = true;
          warning("CAPTURE requested=wgc applied=dda reason=legacy-set-has-no-window-capture; the legacy SET route is desktop-scoped");
        }
        if (windowScale && (!processCreationMatches(command.pid, command.expectedCreation) || !sameProcessSession(command.pid))) {
          resetActive(); runtime.resetGraphics(); lastBounds = {};
          warning("window scaling target identity ended or changed; waiting for a fresh target selection");
          messageAwareDelay(200); continue;
        }
        if (!runtime.usesMonitor(activeWindow)) {
          hideOverlay();
          runtime.resetGraphics();
          runtime.initializeDevice(activeWindow);
          statusLine(windowScale
              ? "INFO Desktop Duplication active on Intel Arc output; SCALE frames are desktop-scoped"
              : "INFO Desktop Duplication active on Intel Arc output; pointer shape may be composed by Windows separately");
        }
        RECT cropBounds = windowScale || command.asr ? clientScreenBounds(activeWindow) : visibleBounds(activeWindow);
        RECT clipped{
          (std::max)(cropBounds.left, runtime.outputBounds.left),
          (std::max)(cropBounds.top, runtime.outputBounds.top),
          (std::min)(cropBounds.right, runtime.outputBounds.right),
          (std::min)(cropBounds.bottom, runtime.outputBounds.bottom)
        };
        const LONG outputWidth = runtime.outputBounds.right - runtime.outputBounds.left;
        const LONG outputHeight = runtime.outputBounds.bottom - runtime.outputBounds.top;
        const LONG requestedWidth = cropBounds.right - cropBounds.left;
        const LONG requestedHeight = cropBounds.bottom - cropBounds.top;
        if (windowScale || command.asr) {
          if (requestedWidth <= 0 || requestedHeight <= 0 || !rectEqual(clipped, cropBounds)) {
            hideOverlay(); lastBounds = {};
            warning(windowScale ? "selected window must be fully visible on one display"
                : "ASR requires a client area smaller than and fully contained within the output; waiting for an eligible windowed game");
            messageAwareDelay(windowScale ? 150 : 250);
            continue;
          }
          if (command.asr && (requestedWidth >= outputWidth || requestedHeight >= outputHeight)) {
            hideOverlay(); lastBounds = {};
            warning("upscaling requires a window smaller than the output display");
            messageAwareDelay(150);
            continue;
          }
        }
        if (clipped.right <= clipped.left || clipped.bottom <= clipped.top) {
          hideOverlay();
          messageAwareDelay(100);
          continue;
        }
        RECT overlayBounds = command.asr ? runtime.outputBounds : clipped;
        runtime.updateSourceGeometry(cropBounds);
        if (!runtime.overlay || !rectEqual(overlayBounds, lastBounds) || runtime.asrMode != command.asr) {
          hideOverlay();
          // Desktop Duplication paces the loop through AcquireNextFrame, so no
          // capture waitable is requested from the presenter on this route.
          runtime.createOverlay(overlayBounds, activeWindow, command.asr);
          runtime.asrMode = command.asr;
          lastBounds = overlayBounds;
        }
        if (windowScale) {
          if (command.asr) {
            if (g_asrFill == ThumbnailFill::Cover && !asrFillCoverReported) {
              asrFillCoverReported = true;
              warning("--asr-fill=cover is only exact on the DWM thumbnail route; window capture keeps fit geometry");
            }
            const ThumbnailPointerMap asrMap = ThumbnailPointerMap::fill(gpuAsrFill(), runtime.outputBounds, cropBounds);
            runtime.viewport = outputLocalRect(asrMap.image, runtime.outputBounds);
            // The transformed physical pointer resides inside the original
            // source window, which can lie outside the enlarged image.
            runtime.setOverlayHitRegion(outputLocalRect(asrMap.hitRegion(), runtime.outputBounds));
            g_mouse.game = activeWindow; g_mouse.gamePid = command.pid; g_mouse.viewport = asrMap.image;
            g_mouse.sourceWidth = static_cast<UINT>(requestedWidth); g_mouse.sourceHeight = static_cast<UINT>(requestedHeight);
            if (g_cursorTransform.active() && !g_cursorTransform.matches(runtime.overlay, activeWindow, command.pid, cropBounds, g_mouse.viewport))
              g_cursorTransform.stop();
          } else {
            runtime.viewport = RECT{0, 0, static_cast<LONG>(runtime.width), static_cast<LONG>(runtime.height)};
            g_mouse.game = nullptr; g_mouse.gamePid = 0; g_mouse.viewport = {}; g_mouse.sourceWidth = g_mouse.sourceHeight = 0;
          }
        } else if (command.asr) {
          const ThumbnailPointerMap asrMap = ThumbnailPointerMap::fill(gpuAsrFill(), runtime.outputBounds, cropBounds);
          runtime.viewport = outputLocalRect(asrMap.image, runtime.outputBounds);
          runtime.setOverlayHitRegion(outputLocalRect(asrMap.hitRegion(), runtime.outputBounds));
          g_mouse.game = activeWindow; g_mouse.gamePid = command.pid; g_mouse.viewport = asrMap.image;
          g_mouse.sourceWidth = static_cast<UINT>(requestedWidth); g_mouse.sourceHeight = static_cast<UINT>(requestedHeight);
        }
        const auto announceActive = [&]() {
          if (activeAnnounced || !runtime.overlayVisible) return;
          statusLine("ACTIVE " + std::to_string(command.pid) + (windowScale ? " SCALE" : command.asr ? " ASR" : ""));
          activeAnnounced = true;
        };
        // AIS still owns the transformed pointer on the desktop route; arming
        // happens after the overlay is shown, exactly like the window route.
        const auto showPresentedOverlay = [&]() -> bool {
          runtime.showOverlay();
          if (windowScale && command.asr && !g_cursorTransform.active()
              && !g_cursorTransform.arm(runtime.overlay, activeWindow, command.pid, cropBounds, g_mouse.viewport)) {
            warning("scaled cursor transform could not start; stopping the selected window overlay");
            return false;
          }
          announceActive();
          return true;
        };
        DXGI_OUTDUPL_FRAME_INFO frameInfo{};
        ComPtr<IDXGIResource> resource;
        const long long acquireStart = runtime.ddaCadenceEnabled ? Runtime::qpc() : 0;
        HRESULT acquireHr = runtime.duplication->AcquireNextFrame(0, &frameInfo, &resource);
        if (runtime.ddaCadenceEnabled) runtime.noteDdaAcquire(acquireStart, Runtime::qpc(), acquireHr);
        if (acquireHr == DXGI_ERROR_WAIT_TIMEOUT) {
          if (runtime.presentationPending) {
            const bool presented = runtime.presentOverlay();
            if (presented && !showPresentedOverlay()) { hideOverlay(); messageAwareDelay(500); continue; }
          }
          const long long idleStart = runtime.ddaCadenceEnabled ? Runtime::qpc() : 0;
          waitForMessages(2);
          if (runtime.ddaCadenceEnabled) runtime.noteDdaIdleWait(idleStart, Runtime::qpc());
          continue;
        }
        if (acquireHr == DXGI_ERROR_ACCESS_LOST) {
          warning("Desktop Duplication access was lost; releasing output and retrying shortly");
          hideOverlay(); runtime.resetGraphics(); lastBounds = {};
          messageAwareDelay(500);
          continue;
        }
        if (FAILED(acquireHr)) throw hresult_error(acquireHr, L"AcquireNextFrame failed");
        struct FrameRelease {
          IDXGIOutputDuplication* duplication;
          void release() { if (duplication) { duplication->ReleaseFrame(); duplication = nullptr; } }
          ~FrameRelease() { release(); }
        } frameRelease{runtime.duplication.Get()};
        if (frameInfo.LastPresentTime.QuadPart == 0 && !runtime.sourceRefreshPending) {
          if (runtime.presentationPending) {
            const bool presented = runtime.presentOverlay();
            if (presented && !showPresentedOverlay()) { hideOverlay(); messageAwareDelay(500); continue; }
          }
          continue;
        }
        bool processingFailed = false;
        bool presented = false;
        try {
          ComPtr<ID3D11Texture2D> desktop;
          HRESULT hr = resource.As(&desktop);
          if (FAILED(hr)) throw hresult_error(hr, L"Query duplicated desktop texture failed");
          D3D11_TEXTURE2D_DESC desktopDesc{}; desktop->GetDesc(&desktopDesc);
          if (outputWidth <= 0 || outputHeight <= 0 || desktopDesc.Width != static_cast<UINT>(outputWidth) || desktopDesc.Height != static_cast<UINT>(outputHeight))
            throw hresult_error(E_INVALIDARG, L"Rotated or mismatched output dimensions are not supported; refusing to render a misaligned crop");
          const UINT left = static_cast<UINT>(clipped.left - runtime.outputBounds.left);
          const UINT top = static_cast<UINT>(clipped.top - runtime.outputBounds.top);
          const UINT cropWidth = static_cast<UINT>(clipped.right - clipped.left);
          const UINT cropHeight = static_cast<UINT>(clipped.bottom - clipped.top);
          if (!runtime.cropTexture || runtime.sourceWidth != cropWidth || runtime.sourceHeight != cropHeight || runtime.cropFormat != desktopDesc.Format) {
            runtime.cropSrv.Reset(); runtime.cropTexture.Reset();
            D3D11_TEXTURE2D_DESC cropDesc = desktopDesc;
            cropDesc.Width = cropWidth; cropDesc.Height = cropHeight; cropDesc.MipLevels = 1; cropDesc.ArraySize = 1;
            cropDesc.SampleDesc.Count = 1; cropDesc.SampleDesc.Quality = 0; cropDesc.Usage = D3D11_USAGE_DEFAULT;
            cropDesc.BindFlags = D3D11_BIND_SHADER_RESOURCE; cropDesc.MiscFlags = 0; cropDesc.CPUAccessFlags = 0;
            if (FAILED(hr = runtime.device->CreateTexture2D(&cropDesc, nullptr, &runtime.cropTexture))) throw hresult_error(hr, L"Create cropped desktop texture failed");
            D3D11_SHADER_RESOURCE_VIEW_DESC view{}; view.Format = desktopDesc.Format;
            view.ViewDimension = D3D11_SRV_DIMENSION_TEXTURE2D; view.Texture2D.MipLevels = 1;
            if (FAILED(hr = runtime.device->CreateShaderResourceView(runtime.cropTexture.Get(), &view, &runtime.cropSrv))) throw hresult_error(hr, L"CreateShaderResourceView failed");
            runtime.cropFormat = desktopDesc.Format;
            runtime.sourceWidth = cropWidth; runtime.sourceHeight = cropHeight;
          }
          D3D11_BOX box{left, top, 0, left + cropWidth, top + cropHeight, 1};
          runtime.context->CopySubresourceRegion(runtime.cropTexture.Get(), 0, 0, 0, 0, desktop.Get(), 0, &box);
          // The duplicated frame is only the copy source. Release it before any
          // shader work or the blocking present so the desktop can hand the
          // next frame over; FrameRelease still covers every earlier exit path
          // and release() is a no-op from here on.
          frameRelease.release();
          runtime.sourceRefreshPending = false;
          // The desktop crop already sits in cropTexture, so the shared FSR1
          // passes run without a second copy.
          if (windowScale) presented = runtime.renderPreparedFrame(cropWidth, cropHeight, command.asr, command.percent);
          else if (command.asr) presented = runtime.renderASR(runtime.cropTexture.Get(), cropWidth, cropHeight);
          else presented = runtime.render(runtime.cropTexture.Get(), cropWidth, cropHeight, command.percent);
          if (presented) {
            const bool needsCursorArm = windowScale && command.asr && !g_cursorTransform.active();
            if (needsCursorArm && !g_cursorTransform.captureCursor()) {
              warning("could not capture the game cursor; stopping the selected window overlay");
              hideOverlay(); messageAwareDelay(500); continue;
            }
            if (!showPresentedOverlay()) messageAwareDelay(500);
          }
        } catch (const hresult_error& e) {
          warning("desktop frame processing failed (HRESULT " + std::to_string(static_cast<unsigned long>(e.code().value)) + "): " + to_string(e.message()));
          hideOverlay(); lastBounds = {};
          processingFailed = true;
        }
        if (processingFailed) messageAwareDelay(500);
      } catch (const hresult_error& e) {
        warning("Desktop Duplication setup failed (HRESULT " + std::to_string(static_cast<unsigned long>(e.code().value)) + "): " + to_string(e.message()));
        hideOverlay(); runtime.resetGraphics(); lastBounds = {};
        messageAwareDelay(500);
      }
    }
  } catch (...) {
    resetActive();
    throw;
  }
  runtime.reportDdaCadence();
  resetActive();
  g_mouseDispatcher.stop();
  CloseHandle(captureFrameEvent);
}

} // namespace

int wmain(int argc, wchar_t** argv) {
  try {
    if (argc == 2 && std::wstring_view(argv[1]) == L"--help") {
      std::wcout << L"ArcPower.ScreenSharpen: stdin commands SCALE <pid> <creation-filetime> <0|1> <0-100>, SET <pid> <0-100>, ASR <...>, or STOP. Test probes: --probe-command-parser, --probe-mouse-mapping, --probe-mouse-dispatcher, --probe-fsr-shader, --probe-capture-pacing, --probe-newest-frame, --probe-present-cadence, --probe-presenter-selection, --probe-log-timestamp, --probe-dda-cadence, --probe-dwm-fill.\n";
      std::wcout << L"Presenter: --presenter=<auto|legacy|flip>. Default auto and legacy both use the shipped legacy composition presenter. flip is an explicit, diagnostic-only opt-in for measurement work and is never selected by default, by ARC_POWER_PRESENTER, or by any fallback path. It is not shippable: cross-process click-through is not demonstrated (HTTRANSPARENT forwards hit-tests only within the owning thread), Present(0,0) blocks the same thread as the message pump and teardown, and measured pacing was identical to legacy. ARC_POWER_PRESENTER accepts only auto|legacy; the CLI flag wins.\n";
      std::wcout << L"Capture (SCALE/AIS path): --capture=<auto|wgc|dda>. ARC_POWER_CAPTURE sets the same value; the CLI flag wins. Default auto: Windows.Graphics.Capture for SCALE. dda is refused for SCALE: Desktop Duplication starves the game's presentation path and has reproduced a GPU crash on Intel Arc, so a SCALE run warns once and uses Windows.Graphics.Capture. The legacy SET verb still uses DXGI Desktop Duplication, where dda is unchanged. An unknown value warns and behaves as auto. INFO PRESENTER reports capture=<none|wgc|dda>: none is the overlay-only diagnostic cell, which starts no capture. An unhonoured request adds captureRequested= and captureReason=.\n";
      std::wcout << L"Presenter probe (diagnostic, fixed duration, no stdin): --probe-presenter=<capture-only|overlay-only|both> --target-pid=<pid> [--probe-seconds=<1..86400>] [--probe-geometry=<client|output>] [--probe-pattern=<static|animated>] [--probe-affinity=<on|off>]\n";
      std::wcout << L"  capture-only: capture and the GPU pass run; the output window is created and stays hidden with SW_HIDE, so it holds no plane; nothing is presented and each admitted frame counts as abandoned.\n";
      std::wcout << L"  overlay-only:  no capture; the overlay content is generated synthetically (static|animated), shown and presented, paced only by the composition waitable.\n";
      std::wcout << L"  both:          capture plus a shown, presented overlay (the full helper path).\n";
      std::wcout << L"  --probe-affinity=off skips SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE), leaving the surface capturable.\n";
      std::wcout << L"  Report lines: INFO PRESENTER path=<..>, INFO PROBE cell=<..> (start and exit), INFO CAPTURE_SUMMARY with abandoned, presentStillDrawing, presentFailures, presentOccluded, superseded, presentedFps and softwareAdmissionDepthMax (software admission depth, not DXGI queue depth). An incompatible --capture request marks the cell invalid (complete=0) instead of relabelling it; overlay-only reports capture=none.\n";
      std::wcout << L"Presenter tuning (diagnostic, legacy + WGC path only): --frame-latency=<1|2> (ARC_POWER_FRAME_LATENCY, default 2) calls SetMaximumFrameLatency on the legacy swap chain and verifies it with GetMaximumFrameLatency; --newest-only=<0|1> (ARC_POWER_NEWEST_ONLY, default 0) drains every queued capture and renders only the newest, counting each replaced frame as superseded. The CLI wins over the environment; an invalid value warns and uses the default. INFO PRESENTER reports latency=<n> waitable=<true|false> newestOnly=<0|1> cadence=<source|display>, and INFO CAPTURE_SUMMARY reports superseded=<n> (never abandoned), duplicatePresents=<n> and cadence=<source|display>.\n";
      std::wcout << L"Present cadence (diagnostic, legacy + WGC path only): --present-cadence=<source|display> (ARC_POWER_PRESENT_CADENCE, default source). source presents one image per captured frame (today's behaviour). display keeps the shader proportional to real captures but presents on every frame-latency-waitable tick, re-presenting the already-sharpened texture when no new capture arrived; such a tick is counted in duplicatePresents=, never in superseded=, abandoned= or renders=. A new capture replaces an unrendered one and counts in superseded=. The CLI wins over the environment; an invalid value warns and uses the default. DDA and the flip presenter are unaffected.\n";
      std::wcout << L"Log timestamps (diagnostic only): the prefix is enabled solely by the explicit --log-timestamps CLI flag, e.g. [12:34:56.789 +1234ms] READY screen-sharpen-v1. ARC_POWER_LOG_TIMESTAMPS is ignored: a managed app launch inherits the app's environment and must never be able to prefix the READY/ACTIVE/IDLE protocol records. Without the flag the output stays byte-identical.\n";
      std::wcout << L"DDA cadence probe (opt-in, inert by default): set ARC_POWER_DDA_CADENCE=1 on a Desktop Duplication run to print INFO DDA_CADENCE at STOP with acquisitionsPerSecond, acquireCallMs, idleWaitMs, presentBlockMs and blockedPercent. It does not change the cadence; use it to judge a future 10-16 ms cadence from a live run.\n";
      std::wcout << L"ASR fill: --asr-fill=<fit|stretch|cover> (ARC_POWER_ASR_FILL, default stretch) selects how the game's client image fills the output. fit letterboxes (1.2x for 1440x900 into 1080p). stretch maps the client onto the whole output, 4/3 by 6/5 for that source (11.1% anisotropy), with no bars. cover scales uniformly by 4/3 into a 1920x1200 image at y=-60, so client rows [45,855) are visible and the rest is cropped. One geometry supplies the DWM destination, the host input region, the message map and the enlarged pointer sprite; the CLI wins over the environment and an invalid value warns and keeps stretch. cover is exact only on the DWM thumbnail route: window capture keeps fit geometry and warns once.\n";
      std::wcout << L"DWM fill probe (diagnostic, self-contained windows, no game): --probe-dwm-fill creates a patterned 1440x900 source and a full-output host, registers a thumbnail to the whole output, reads the host's own pixels back from the screen and prints INFO DWM_FILL with the measured column/row spacing and first line, plus whether the mapping is stretched, letterboxed or cropped.\n";
      return 0;
    }
    if (argc == 2 && std::wstring_view(argv[1]) == L"--probe-command-parser") return nativeCommandParserProbe() ? 0 : 1;
    if (argc == 2 && std::wstring_view(argv[1]) == L"--probe-log-timestamp") return nativeLogTimestampProbe() ? 0 : 1;
    if (argc == 2 && std::wstring_view(argv[1]) == L"--probe-dda-cadence") return nativeDdaCadenceProbe() ? 0 : 1;
    if (argc == 2 && std::wstring_view(argv[1]) == L"--probe-capture-pacing") return nativeCapturePacingProbe() ? 0 : 1;
    if (argc == 2 && std::wstring_view(argv[1]) == L"--probe-newest-frame") return nativeNewestFrameProbe() ? 0 : 1;
    if (argc == 2 && std::wstring_view(argv[1]) == L"--probe-present-cadence") return nativePresentCadenceProbe() ? 0 : 1;
    if (argc == 2 && std::wstring_view(argv[1]) == L"--probe-mouse-mapping") return nativeMouseMappingProbe() ? 0 : 1;
    if (argc == 2 && std::wstring_view(argv[1]) == L"--probe-cursor-transform") return CursorTransform::probe() && thumbnailCursorProbe() ? 0 : 1;
    if (argc == 2 && std::wstring_view(argv[1]) == L"--probe-mouse-dispatcher") return nativeMouseDispatcherProbe() ? 0 : 1;
    if (argc == 2 && std::wstring_view(argv[1]) == L"--probe-fsr-shader") return fsrShaderCompileProbe() ? 0 : 1;
    if (argc == 2 && std::wstring_view(argv[1]) == L"--probe-presenter-selection") return nativePresenterSelectionProbe() ? 0 : 1;
    if (!SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)) {
      DWORD dpiError = GetLastError();
      DWORD failure = dpiError;
      DPI_AWARENESS_CONTEXT currentContext = GetThreadDpiAwarenessContext();
      const bool alreadyPerMonitorAware =
          AreDpiAwarenessContextsEqual(currentContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
          || AreDpiAwarenessContextsEqual(currentContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE);
      bool dpiReady = dpiError == ERROR_ACCESS_DENIED && alreadyPerMonitorAware;
      if (!dpiReady && dpiError == ERROR_INVALID_PARAMETER) {
        // Per-monitor V2 was added after the earliest Windows 10 release this
        // helper can run on. Fall back only to per-monitor awareness.
        dpiReady = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE) != FALSE;
        if (!dpiReady) {
          failure = GetLastError();
          if (failure == ERROR_ACCESS_DENIED) {
            currentContext = GetThreadDpiAwarenessContext();
            dpiReady = AreDpiAwarenessContextsEqual(currentContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE);
          }
        }
      }
      if (!dpiReady) {
        error("unable to enable per-monitor DPI awareness (Win32 " + std::to_string(failure) + ")");
        return 2;
      }
    }
    // The DWM fill probe composes real windows, so it runs only after the
    // process is per-monitor-v2 aware: its screen coordinates are physical.
    if (argc == 2 && std::wstring_view(argv[1]) == L"--probe-dwm-fill") return nativeDwmFillProbe() ? 0 : 1;

    // Timestamp prefixes require the explicit CLI flag. The environment is
    // never consulted, so a managed app launch cannot prefix protocol records.
    for (int index = 1; index < argc; ++index) {
      if (std::wstring_view(argv[index]) == L"--log-timestamps") g_logTimestampsEnabled = true;
    }

    // Presenter precedence: --presenter wins over ARC_POWER_PRESENTER, which
    // wins over the default auto. An invalid CLI value is fatal; an invalid
    // environment value (including flip, which is CLI-only) is reported and
    // ignored.
    std::string cliPresenter;
    bool cliPresenterPresent = false;
    for (int index = 1; index < argc; ++index) {
      std::wstring_view value;
      if (probeValue(std::wstring_view(argv[index]), L"--presenter=", value)) {
        cliPresenter.assign(value.begin(), value.end());
        cliPresenterPresent = true;
      }
    }
    const std::string envPresenter = presenterEnvironmentValue();
    const PresenterChoice presenterSetting =
        presenterChoice(cliPresenter, cliPresenterPresent, envPresenter, !envPresenter.empty());
    if (!presenterSetting.valid) {
      if (cliPresenterPresent) { error("--presenter expects auto|legacy|flip"); return 2; }
      warning("ARC_POWER_PRESENTER expects auto|legacy; flip is CLI-only; using the legacy default");
    }
    g_presenterPreference = presenterSetting.valid ? presenterSetting.preference : PresenterPreference::Auto;

    // Capture precedence: --capture wins over ARC_POWER_CAPTURE, which wins
    // over the default auto. Unlike the presenter, an unknown value is never
    // fatal: it warns and behaves as auto.
    std::string cliCapture;
    bool cliCapturePresent = false;
    for (int index = 1; index < argc; ++index) {
      std::wstring_view value;
      if (probeValue(std::wstring_view(argv[index]), L"--capture=", value)) {
        cliCapture.assign(value.begin(), value.end());
        cliCapturePresent = true;
      }
    }
    const std::string envCapture = captureEnvironmentValue();
    const CaptureChoice captureSetting =
        captureChoice(cliCapture, cliCapturePresent, envCapture, !envCapture.empty());
    if (!captureSetting.valid) {
      warning(cliCapturePresent ? "--capture expects auto|wgc|dda; using auto"
          : "ARC_POWER_CAPTURE expects auto|wgc|dda; using auto");
    }
    g_capturePreference = captureSetting.valid ? captureSetting.preference : CapturePreference::Auto;

    // Frame-latency and newest-only share the same precedence rule: CLI, then
    // environment, then the default. Unlike a bad presenter value, a bad value
    // here is never fatal: it warns and falls back to the default.
    std::string cliFrameLatency;
    bool cliFrameLatencyPresent = false;
    for (int index = 1; index < argc; ++index) {
      std::wstring_view value;
      if (probeValue(std::wstring_view(argv[index]), L"--frame-latency=", value)) {
        cliFrameLatency.assign(value.begin(), value.end());
        cliFrameLatencyPresent = true;
      }
    }
    const std::string envFrameLatency = environmentText(L"ARC_POWER_FRAME_LATENCY");
    const FrameLatencyChoice frameLatencySetting = frameLatencyChoice(
        cliFrameLatency, cliFrameLatencyPresent, envFrameLatency, !envFrameLatency.empty());
    if (!frameLatencySetting.valid) warning(frameLatencyWarningText(cliFrameLatencyPresent));
    g_frameLatency = frameLatencySetting.valid ? frameLatencySetting.latency : kDefaultFrameLatency;

    std::string cliNewestOnly;
    bool cliNewestOnlyPresent = false;
    for (int index = 1; index < argc; ++index) {
      std::wstring_view value;
      if (probeValue(std::wstring_view(argv[index]), L"--newest-only=", value)) {
        cliNewestOnly.assign(value.begin(), value.end());
        cliNewestOnlyPresent = true;
      }
    }
    const std::string envNewestOnly = environmentText(L"ARC_POWER_NEWEST_ONLY");
    const NewestOnlyChoice newestOnlySetting = newestOnlyChoice(
        cliNewestOnly, cliNewestOnlyPresent, envNewestOnly, !envNewestOnly.empty());
    if (!newestOnlySetting.valid) warning(newestOnlyWarningText(cliNewestOnlyPresent));
    g_newestOnly = newestOnlySetting.valid ? newestOnlySetting.newestOnly : kDefaultNewestOnly;

    std::string cliPresentCadence;
    bool cliPresentCadencePresent = false;
    for (int index = 1; index < argc; ++index) {
      std::wstring_view value;
      if (probeValue(std::wstring_view(argv[index]), L"--present-cadence=", value)) {
        cliPresentCadence.assign(value.begin(), value.end());
        cliPresentCadencePresent = true;
      }
    }
    const std::string envPresentCadence = environmentText(L"ARC_POWER_PRESENT_CADENCE");
    const PresentCadenceChoice presentCadenceSetting = presentCadenceChoice(
        cliPresentCadence, cliPresentCadencePresent, envPresentCadence, !envPresentCadence.empty());
    if (!presentCadenceSetting.valid) warning(presentCadenceWarningText(cliPresentCadencePresent));
    g_presentCadence = presentCadenceSetting.valid ? presentCadenceSetting.cadence : kDefaultPresentCadence;

    // --asr-fill: the CLI wins over the environment; a bad value warns and
    // keeps the stretch default instead of failing a managed launch.
    std::string cliAsrFill;
    bool cliAsrFillPresent = false;
    for (int index = 1; index < argc; ++index) {
      std::wstring_view value;
      if (probeValue(std::wstring_view(argv[index]), L"--asr-fill=", value)) {
        cliAsrFill.assign(value.begin(), value.end());
        cliAsrFillPresent = true;
      }
    }
    const std::string envAsrFill = environmentText(L"ARC_POWER_ASR_FILL");
    const AsrFillChoice asrFillSetting =
        asrFillChoice(cliAsrFill, cliAsrFillPresent, envAsrFill, !envAsrFill.empty());
    if (!asrFillSetting.valid) warning(asrFillWarningText(cliAsrFillPresent));
    g_asrFill = asrFillSetting.valid ? asrFillSetting.fill : ThumbnailFill::Stretch;

    ProbeOptions probe{};
    const ProbeParse probeParse = parseProbeArguments(argc, argv, probe);
    if (probeParse == ProbeParse::Invalid) return 2;
    if (probeParse == ProbeParse::Requested) return runPresenterProbe(probe) ? 0 : 2;
    run();
    return 0;
  } catch (const hresult_error& e) {
    error("fatal HRESULT " + std::to_string(static_cast<unsigned long>(e.code().value)) + ": " + to_string(e.message()));
    return 2;
  } catch (const std::exception& e) {
    error(std::string("fatal: ") + e.what());
    return 2;
  } catch (...) {
    error("fatal: unknown native error");
    return 2;
  }
}
