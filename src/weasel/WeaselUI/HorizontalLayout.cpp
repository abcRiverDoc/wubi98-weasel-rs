#include "HorizontalLayout.h"
#include <WeaselCoreLink.h>

// UI 层没有 TsDiagUI（那是 TSF 层 CandidateList.cpp 里的 static 函数），
// LOG(INFO) 只进调试器不落盘。影子比对必须能离线看，所以单独写一份文件。
// 路径：%TEMP%\weasel_layout_shadow.log
static void ShadowLogFile(const char* line) {
  wchar_t dir[MAX_PATH] = {0};
  if (!::GetTempPathW(MAX_PATH, dir))
    return;
  std::wstring path = std::wstring(dir) + L"weasel_layout_shadow.log";
  FILE* f = nullptr;
  if (_wfopen_s(&f, path.c_str(), L"a") == 0 && f) {
    std::fputs(line, f);
    std::fputc('\n', f);
    std::fclose(f);
  }
}
#include <cstdio>
#include <string>
#include <string>
#include <vector>
#include <vector>

using namespace weasel;

void HorizontalLayout::DoLayout() {
  int width = offsetX + real_margin_x, height = offsetY + real_margin_y;
  int w = offsetX + real_margin_x;

  /* calc mark_text sizes */
  int base_offset = _CalcMarkMetrics(false);

  // calc page indicator
  int pgw = 0, pgh = 0;
  _CalcPageIndicator(false, pgw, pgh);

  /* Preedit */
  if (!IsInlinePreedit() && !_context.preedit.str.empty()) {
    _LayoutInlineRect(_preeditSize, false, true, pgw, pgh, w, width, height,
                      _preeditRect);
  }

  /* Auxiliary */
  if (!_context.aux.str.empty()) {
    _LayoutInlineRect(_auxSize, false, false, pgw, pgh, w, width, height,
                      _auxiliaryRect);
  }

  // ---------------------------------------------------------------------
  // 2026-11-18：Rust 布局的**影子比对**（不影响主路径）
  //
  // 迁移进行到「候选窗布局」这一层，已经有一套 Rust 实现
  // （`weasel_core/src/layout.rs`），但它从未在真实环境下与 C++ 结果对照过 ——
  // 单测只能证明「按我理解的算法算对了」，不能证明「跟 C++ 一致」。
  //
  // 所以这里在走完 C++ 原逻辑之前，先用**同一批测量结果**跑一遍 Rust，
  // 循环结束后逐个矩形比对，把差异写进日志。主路径仍用 C++ 的结果，
  // 出任何问题都不影响显示。等日志长期无差异后再切换。
  // ---------------------------------------------------------------------
  bool shadow_ok = false;
  std::vector<int> shadow_rects;  // 每候选 16 个整数 + 1 行号
  int shadow_cw = 0, shadow_ch = 0;
  if (weasel_core_link::Available() && candidates_count > 0) {
    std::string wire;
    char buf[256];
    std::snprintf(buf, sizeof(buf),
                  "%d\x1f%d\x1f%d\x1f%d\x1f%d\x1f%d\x1f%d\x1f%d\x1f%d\x1f%d\x1f%d\x1f%d\x1f%d\x1f%d\x1f%d\n",
                  offsetX, offsetY, real_margin_x, real_margin_y,
                  _style.candidate_spacing, _style.hilite_spacing,
                  _style.max_width, _style.min_width, _style.min_height,
                  _style.border, _style.spacing,
                  static_cast<int>(_style.align_type), id, base_offset,
                  candidates_count);
    wire += buf;
    for (int i = 0; i < candidates_count && i < MAX_CANDIDATES_COUNT; ++i) {
      const auto& ls = _candidateLabelSizes[i];
      const auto& ts = _candidateTextSizes[i];
      const auto& cs = _candidateCommentSizes[i];
      bool cmtFontNotTrans =
          (i == id && (_style.hilited_comment_text_color & 0xff000000)) ||
          (i != id && (_style.comment_text_color & 0xff000000));
      bool has_cmt = !comments.at(i).str.empty() && cmtFontValid && cmtFontNotTrans;
      std::snprintf(buf, sizeof(buf), "%d\x1f%d\x1f%d\x1f%d\x1f%d\x1f%d\x1f%d\n",
                    ls.cx, ls.cy, ts.cx, ts.cy, cs.cx, cs.cy, has_cmt ? 1 : 0);
      wire += buf;
    }
    std::string out;
    if (weasel_core_link::LayoutHorizontal(wire, &out) && !out.empty()) {
      // 解析：首行 cw/ch/n，之后每行 4 组 "l,t,r,b" + row
      size_t pos = 0;
      std::vector<std::string> lines;
      while (pos < out.size()) {
        size_t nl = out.find('\n', pos);
        std::string line = (nl == std::string::npos) ? out.substr(pos) : out.substr(pos, nl - pos);
        pos = (nl == std::string::npos) ? out.size() : nl + 1;
        if (!line.empty() && line.back() == '\r')
          line.pop_back();
        if (!line.empty())
          lines.push_back(line);
      }
      if (!lines.empty()) {
        // 首行的三个数用 \x1f 分隔
        std::vector<std::string> head;
        size_t st = 0;
        const std::string& h = lines[0];
        for (;;) {
          size_t sp = h.find('\x1f', st);
          if (sp == std::string::npos) {
            head.push_back(h.substr(st));
            break;
          }
          head.push_back(h.substr(st, sp - st));
          st = sp + 1;
        }
        if (head.size() >= 3) {
          shadow_cw = atoi(head[0].c_str());
          shadow_ch = atoi(head[1].c_str());
          size_t want = static_cast<size_t>(atoi(head[2].c_str()));
          if (want == static_cast<size_t>(candidates_count) && lines.size() >= want + 1) {
            for (size_t k = 1; k <= want; ++k) {
              const std::string& ln = lines[k];
              std::vector<std::string> parts;
              size_t ss = 0;
              for (;;) {
                size_t sp = ln.find('\x1f', ss);
                if (sp == std::string::npos) {
                  parts.push_back(ln.substr(ss));
                  break;
                }
                parts.push_back(ln.substr(ss, sp - ss));
                ss = sp + 1;
              }
              if (parts.size() < 5)
                break;
              for (size_t r = 0; r < 4; ++r) {
                int a = 0, b = 0, c = 0, d = 0;
                if (std::sscanf(parts[r].c_str(), "%d,%d,%d,%d", &a, &b, &c, &d) == 4) {
                  shadow_rects.push_back(a);
                  shadow_rects.push_back(b);
                  shadow_rects.push_back(c);
                  shadow_rects.push_back(d);
                }
              }
              shadow_rects.push_back(atoi(parts[4].c_str()));
            }
            shadow_ok = (shadow_rects.size() == want * 17);
          }
        }
      }
    }
  }

  int row_cnt = 0;
  int max_width_of_rows = 0;
  std::vector<int> height_of_rows(candidates_count);
  std::vector<int> row_of_candidate(candidates_count);
  std::vector<int> mintop_of_rows(candidates_count);
  // only when there are candidates
  if (candidates_count) {
    w = offsetX + real_margin_x;
    for (auto i = 0; i < candidates_count && i < MAX_CANDIDATES_COUNT; ++i) {
      int current_cand_width = 0;
      if (i > 0)
        w += _style.candidate_spacing;
      if (id == i)
        w += base_offset;
      /* Label */
      const auto& labelSize = _candidateLabelSizes[i];
      _candidateLabelRects[i].SetRect(w, height, w + labelSize.cx,
                                      height + labelSize.cy);
      w += labelSize.cx;
      current_cand_width += labelSize.cx;

      /* Text */
      w += _style.hilite_spacing;
      const auto& textSize = _candidateTextSizes[i];
      _candidateTextRects[i].SetRect(w, height, w + textSize.cx,
                                     height + textSize.cy);
      w += textSize.cx;
      current_cand_width += (textSize.cx + _style.hilite_spacing);

      /* Comment */
      bool cmtFontNotTrans =
          (i == id && (_style.hilited_comment_text_color & 0xff000000)) ||
          (i != id && (_style.comment_text_color & 0xff000000));
      if (!comments.at(i).str.empty() && cmtFontValid && cmtFontNotTrans) {
        const auto& commentSize = _candidateCommentSizes[i];
        w += _style.hilite_spacing;
        _candidateCommentRects[i].SetRect(w, height, w + commentSize.cx,
                                          height + commentSize.cy);
        w += commentSize.cx;
        current_cand_width += (commentSize.cx + _style.hilite_spacing);
      } else /* Used for highlighted candidate calculation below */
        _candidateCommentRects[i].SetRect(w, height, w, height + textSize.cy);

      int base_left = (i == id) ? _candidateLabelRects[i].left - base_offset
                                : _candidateLabelRects[i].left;
      // if not the first candidate of current row, and current candidate's
      // right > _style.max_width
      if (_style.max_width > 0 && (base_left > real_margin_x + offsetX) &&
          (_candidateCommentRects[i].right - offsetX + real_margin_x >
           _style.max_width)) {
        // max_width_of_rows current row
        max_width_of_rows =
            MAX(max_width_of_rows, _candidateCommentRects[i - 1].right);
        w = offsetX + real_margin_x + (i == id ? base_offset : 0);
        int ofx = w - _candidateLabelRects[i].left;
        int ofy = height_of_rows[row_cnt] + _style.candidate_spacing;
        // offset rects to next row
        _candidateLabelRects[i].OffsetRect(ofx, ofy);
        _candidateTextRects[i].OffsetRect(ofx, ofy);
        _candidateCommentRects[i].OffsetRect(ofx, ofy);
        // max width of next row, if it's the last candidate, make sure
        // max_width_of_rows calc right
        max_width_of_rows =
            MAX(max_width_of_rows, _candidateCommentRects[i].right);
        mintop_of_rows[row_cnt] = height;
        height += ofy;
        // re calc rect position, decrease offsetX for origin
        w += current_cand_width;
        row_cnt++;
      } else
        max_width_of_rows = MAX(max_width_of_rows, w);
      // calculate height of current row is the max of three rects
      mintop_of_rows[row_cnt] = height;
      height_of_rows[row_cnt] = MAX(
          height_of_rows[row_cnt], _candidateLabelRects[i].Height(),
          _candidateTextRects[i].Height(), _candidateCommentRects[i].Height());
      // set row info of current candidate
      row_of_candidate[i] = row_cnt;
    }

    // reposition for alignment, exp when rect height not equal to
    // height_of_rows
    for (auto i = 0; i < candidates_count && i < MAX_CANDIDATES_COUNT; ++i) {
      int base_left = (i == id) ? _candidateLabelRects[i].left - base_offset
                                : _candidateLabelRects[i].left;
      const int height_of_current_raw = height_of_rows[row_of_candidate[i]];
      _candidateRects[i].SetRect(
          base_left, mintop_of_rows[row_of_candidate[i]],
          _candidateCommentRects[i].right,
          mintop_of_rows[row_of_candidate[i]] + height_of_current_raw);
      if (_style.align_type != UIStyle::ALIGN_TOP) {
        int ol = 0, ot = 0, oc = 0;
        if (_style.align_type == UIStyle::ALIGN_CENTER) {
          ol = (height_of_current_raw - _candidateLabelRects[i].Height()) / 2;
          ot = (height_of_current_raw - _candidateTextRects[i].Height()) / 2;
          oc = (height_of_current_raw - _candidateCommentRects[i].Height()) / 2;
        } else if (_style.align_type == UIStyle::ALIGN_BOTTOM) {
          ol = (height_of_current_raw - _candidateLabelRects[i].Height());
          ot = (height_of_current_raw - _candidateTextRects[i].Height());
          oc = (height_of_current_raw - _candidateCommentRects[i].Height());
        }
        _candidateLabelRects[i].OffsetRect(0, ol);
        _candidateTextRects[i].OffsetRect(0, ot);
        _candidateCommentRects[i].OffsetRect(0, oc);
      }
    }
    height = mintop_of_rows[row_cnt] + height_of_rows[row_cnt] - offsetY;
    width = MAX(width, max_width_of_rows);
  } else {
    height -= _style.spacing + offsetY;
    width += _style.hilite_spacing + _style.border;
  }

  width += real_margin_x;
  height += real_margin_y;

  if (candidates_count) {
    width = MAX(width, _style.min_width);
    height = MAX(height, _style.min_height);
  }
  if (candidates_count) {
    for (auto i = 0; i < candidates_count && i < MAX_CANDIDATES_COUNT; ++i) {
      // make rightest candidate's rect right the same for better look
      if ((i < candidates_count - 1 &&
           row_of_candidate[i] < row_of_candidate[i + 1]) ||
          (i == candidates_count - 1))
        _candidateRects[i].right = width - real_margin_x;
    }
  }
  // 影子比对结果（见上方注释）：把差异写进日志，主路径不受影响。
  if (shadow_ok) {
    int diff = 0;
    std::string detail;
    char b2[160];
    for (size_t i = 0; i < static_cast<size_t>(candidates_count); ++i) {
      const CRect& lr = _candidateLabelRects[i];
      const CRect& tr = _candidateTextRects[i];
      const CRect& cr = _candidateCommentRects[i];
      const CRect& rr = _candidateRects[i];
      const int mine[16] = {lr.left, lr.top, lr.right, lr.bottom, tr.left, tr.top,
                            tr.right, tr.bottom, cr.left, cr.top, cr.right,
                            cr.bottom, rr.left, rr.top, rr.right, rr.bottom};
      for (int k = 0; k < 16; ++k) {
        if (mine[k] != shadow_rects[i * 17 + static_cast<size_t>(k)]) {
          ++diff;
          if (detail.size() < 600) {
            std::snprintf(b2, sizeof(b2), "cand%zu[%d] cpp=%d rust=%d; ", i, k,
                          mine[k], shadow_rects[i * 17 + static_cast<size_t>(k)]);
            detail += b2;
          }
        }
      }
    }
    if (diff) {
      char sb[720];
      std::snprintf(sb, sizeof(sb), "layout shadow diff=%d %s", diff,
                    detail.c_str());
      ShadowLogFile(sb);
    } else {
      static bool logged_once = false;
      if (!logged_once) {
        logged_once = true;
        LOG(INFO) << "layout shadow consistent (" << candidates_count
                  << " candidates, content " << shadow_cw << "x" << shadow_ch << ")";
      }
    }
  }

  _highlightRect = _candidateRects[id];
  _UpdateStatusIconLayout(&width, &height);
  _contentSize.SetSize(width + offsetX, height + 2 * offsetY);
  _contentRect.SetRect(0, 0, _contentSize.cx, _contentSize.cy);

  // calc page indicator
  if (_pageEnabled && candidates_count && !_style.inline_preedit) {
    int _prex = _contentSize.cx - offsetX - real_margin_x +
                _style.hilite_padding_x - pgw;
    int _prey =
        (_preeditRect.top + _preeditRect.bottom) / 2 - _pagePrevSize.cy / 2;
    _prePageRect.SetRect(_prex, _prey, _prex + _pagePrevSize.cx,
                         _prey + _pagePrevSize.cy);
    _nextPageRect.SetRect(
        _prePageRect.right + _style.hilite_spacing, _prey,
        _prePageRect.right + _style.hilite_spacing + _pageNextSize.cx,
        _prey + _pageNextSize.cy);
    if (ShouldDisplayStatusIcon()) {
      _prePageRect.OffsetRect(-STATUS_ICON_SIZE, 0);
      _nextPageRect.OffsetRect(-STATUS_ICON_SIZE, 0);
    }
  }

  // prepare temp rect _bgRect for roundinfo calculation
  CopyRect(_bgRect, _contentRect);
  _bgRect.DeflateRect(offsetX + 1, offsetY + 1);
  // prepare round info for single row status, only for single row situation
  _PrepareRoundInfo();
  // readjust for multi rows
  if (row_cnt)  // row_cnt > 0, at least 2 candidates
  {
    _roundInfo[0].IsBottomLeftNeedToRound = !_roundInfo[0].Hemispherical;
    _roundInfo[candidates_count - 1].IsTopRightNeedToRound =
        !_roundInfo[candidates_count - 1].Hemispherical;
    for (auto i = 1; i < candidates_count; i++) {
      if (_roundInfo[i].Hemispherical) {
        if (row_of_candidate[i - 1] == row_of_candidate[i] - 1) {
          if (row_of_candidate[i] == row_cnt)
            _roundInfo[i].IsBottomLeftNeedToRound = true;
          if (row_of_candidate[i - 1] == 0)
            _roundInfo[i - 1].IsTopRightNeedToRound =
                _style.inline_preedit || !_roundInfo[i - 1].Hemispherical;
          else
            _roundInfo[i - 1].IsTopRightNeedToRound =
                !_roundInfo[i - 1].Hemispherical;
        }
      }
    }
  }

  // Precompute preedit sub-rectangles
  _PrecomputePreeditRects(_preeditRect, _context.preedit, _preeditBeforeRect,
                          _preeditHiliteRect, _preeditAfterRect);

  // Precompute auxiliary sub-rectangles
  _PrecomputePreeditRects(_auxiliaryRect, _context.aux, _auxBeforeRect,
                          _auxHiliteRect, _auxAfterRect);

  // truely draw content size calculation
  _contentRect.DeflateRect(offsetX, offsetY);
}
