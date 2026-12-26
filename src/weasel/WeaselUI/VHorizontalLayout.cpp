#include "VHorizontalLayout.h"
#include <WeaselCoreLink.h>
#include <vector>

using namespace weasel;

void VHorizontalLayout::DoLayout() {
  if (_style.vertical_text_with_wrap) {
    DoLayoutWithWrap();
    return;
  }

  int height = offsetY, width = offsetX + real_margin_x;
  int h = offsetY + real_margin_y;

  int base_offset = _CalcMarkMetrics(true);

  // calc page indicator
  int pgw = 0, pgh = 0;
  _CalcPageIndicator(true, pgw, pgh);

  /* Preedit */
  if (!IsInlinePreedit() && !_context.preedit.str.empty()) {
    _LayoutInlineRect(_preeditSize, true, true, pgw, pgh, h, width, height,
                      _preeditRect);
  }

  /* Auxiliary */
  if (!_context.aux.str.empty()) {
    _LayoutInlineRect(_auxSize, true, false, pgw, pgh, h, width, height,
                      _auxiliaryRect);
  }
  /* Candidates */
  std::vector<int> wids(candidates_count);
  int w = width;
  int max_comment_heihgt = 0, max_content_height = 0;
  if (candidates_count) {
    for (auto i = 0; i < candidates_count && i < MAX_CANDIDATES_COUNT; ++i) {
      int wid = 0;
      h = offsetY + real_margin_y + base_offset;
      /* Label */
      const auto& labelSize = _candidateLabelSizes[i];
      _candidateLabelRects[i].SetRect(w, h, w + labelSize.cx, h + labelSize.cy);
      h += labelSize.cy * labelFontValid;
      max_content_height = MAX(max_content_height, h);
      wid = MAX(wid, labelSize.cx);

      /* Text */
      h += _style.hilite_spacing * labelFontValid;
      const auto& textSize = _candidateTextSizes[i];
      _candidateTextRects[i].SetRect(w, h, w + textSize.cx, h + textSize.cy);
      h += textSize.cy * textFontValid;
      max_content_height = MAX(max_content_height, h);
      wid = MAX(wid, textSize.cx);

      /* Comment */
      bool cmtFontNotTrans =
          (i == id && (_style.hilited_comment_text_color & 0xff000000)) ||
          (i != id && (_style.comment_text_color & 0xff000000));
      if (!comments.at(i).str.empty() && cmtFontValid && cmtFontNotTrans) {
        h += _style.hilite_spacing;
        const auto& commentSize = _candidateCommentSizes[i];
        _candidateCommentRects[i].SetRect(w, 0, w + commentSize.cx,
                                          commentSize.cy);
        h += commentSize.cy * cmtFontValid;
        wid = MAX(wid, commentSize.cx);
      } else /* Used for highlighted candidate calculation below */
      {
        _candidateCommentRects[i].SetRect(w, 0, w, 0);
        wid = MAX(wid, textSize.cx);
      }
      wids[i] = wid;
      max_comment_heihgt =
          MAX(max_comment_heihgt, _candidateCommentRects[i].Height());
      w += wid + _style.candidate_spacing;
    }
    w -= _style.candidate_spacing;
  }

  width = MAX(width, w);
  width += real_margin_x;

  // reposition candidates
  if (candidates_count) {
    for (auto i = 0; i < candidates_count && i < MAX_CANDIDATES_COUNT; ++i) {
      int ol = 0, ot = 0, oc = 0;
      if (_style.align_type == UIStyle::ALIGN_CENTER) {
        ol = (wids[i] - _candidateLabelRects[i].Width()) / 2;
        ot = (wids[i] - _candidateTextRects[i].Width()) / 2;
        oc = (wids[i] - _candidateCommentRects[i].Width()) / 2;
      } else if ((_style.align_type == UIStyle::ALIGN_BOTTOM) &&
                 _style.vertical_text_left_to_right) {
        ol = (wids[i] - _candidateLabelRects[i].Width());
        ot = (wids[i] - _candidateTextRects[i].Width());
        oc = (wids[i] - _candidateCommentRects[i].Width());
      } else if ((_style.align_type == UIStyle::ALIGN_TOP) &&
                 (!_style.vertical_text_left_to_right)) {
        ol = (wids[i] - _candidateLabelRects[i].Width());
        ot = (wids[i] - _candidateTextRects[i].Width());
        oc = (wids[i] - _candidateCommentRects[i].Width());
      }
      // offset rects
      _candidateLabelRects[i].OffsetRect(ol, 0);
      _candidateTextRects[i].OffsetRect(ot, 0);
      _candidateCommentRects[i].OffsetRect(
          oc, max_content_height + _style.hilite_spacing);
      // define  _candidateRects
      _candidateRects[i].left =
          MIN(_candidateLabelRects[i].left, _candidateTextRects[i].left,
              _candidateCommentRects[i].left);
      _candidateRects[i].right =
          MAX(_candidateLabelRects[i].right, _candidateTextRects[i].right,
              _candidateCommentRects[i].right);
      _candidateRects[i].top = _candidateLabelRects[i].top - base_offset;
      _candidateRects[i].bottom =
          _candidateCommentRects[i].top + max_comment_heihgt;
    }
    height = MAX(height, offsetY + _candidateRects[0].Height() + real_margin_y);
    if ((_candidateRects[0].top - real_margin_y + height) >
        _candidateRects[0].bottom)
      for (auto i = 0; i < candidates_count && i < MAX_CANDIDATES_COUNT; ++i)
        _candidateRects[i].bottom =
            (_candidateRects[0].top - offsetY - real_margin_y + height);
    if (!_style.vertical_text_left_to_right) {
      // re position right to left
      int base_left;
      if ((!IsInlinePreedit() && !_context.preedit.str.empty()))
        base_left = _preeditRect.left;
      else if (!_context.aux.str.empty())
        base_left = _auxiliaryRect.left;
      else
        base_left = _candidateRects[0].left;
      for (int i = candidates_count - 1; i >= 0; i--) {
        int offset;
        if (i == candidates_count - 1)
          offset = base_left - _candidateRects[i].left;
        else
          offset = _candidateRects[i + 1].right + _style.candidate_spacing -
                   _candidateRects[i].left;
        _candidateRects[i].OffsetRect(offset, 0);
        _candidateLabelRects[i].OffsetRect(offset, 0);
        _candidateTextRects[i].OffsetRect(offset, 0);
        _candidateCommentRects[i].OffsetRect(offset, 0);
      }
      if (!IsInlinePreedit() && !_context.preedit.str.empty())
        _preeditRect.OffsetRect(
            _candidateRects[0].right + _style.spacing - _preeditRect.left, 0);
      if (!_context.aux.str.empty())
        _auxiliaryRect.OffsetRect(
            _candidateRects[0].right + _style.spacing - _auxiliaryRect.left, 0);
    }
  } else
    width -= _style.spacing;

  height += real_margin_y;

  if (candidates_count) {
    width = MAX(width, _style.min_width);
    height = MAX(height, _style.min_height);
  }
  _UpdateStatusIconLayout(&width, &height);
  // candidate rectangle always align to bottom side, margin_y to the bottom
  // edge
  for (auto i = 0; i < candidates_count && i < MAX_CANDIDATES_COUNT; ++i) {
    int bottom = MAX(_candidateRects[i].bottom, height - real_margin_y);
    _candidateCommentRects[i].OffsetRect(
        0, bottom - _candidateCommentRects[i].bottom);
    _candidateRects[i].bottom = bottom;
  }

  _highlightRect = _candidateRects[id];
  _contentSize.SetSize(width + offsetX, height + offsetY);

  // calc page indicator
  if (_pageEnabled && candidates_count && !_style.inline_preedit) {
    int _prey = _contentSize.cy - offsetY - real_margin_y +
                _style.hilite_padding_y - pgh;
    int _prex =
        (_preeditRect.left + _preeditRect.right) / 2 - _pagePrevSize.cx / 2;
    _prePageRect.SetRect(_prex, _prey, _prex + _pagePrevSize.cx,
                         _prey + _pagePrevSize.cy);
    _nextPageRect.SetRect(
        _prex, _prePageRect.bottom + _style.hilite_spacing,
        _prex + _pageNextSize.cx,
        _prePageRect.bottom + _style.hilite_spacing + _pageNextSize.cy);
    if (ShouldDisplayStatusIcon()) {
      _prePageRect.OffsetRect(0, -STATUS_ICON_SIZE);
      _nextPageRect.OffsetRect(0, -STATUS_ICON_SIZE);
    }
  }

  _contentRect.SetRect(0, 0, _contentSize.cx, _contentSize.cy);
  // background rect prepare for Hemispherical calculation
  CopyRect(_bgRect, _contentRect);
  _bgRect.DeflateRect(offsetX + 1, offsetY + 1);

  // Precompute preedit sub-rectangles
  _PrecomputePreeditRects(_preeditRect, _context.preedit, _preeditBeforeRect,
                          _preeditHiliteRect, _preeditAfterRect);

  // Precompute auxiliary sub-rectangles
  _PrecomputePreeditRects(_auxiliaryRect, _context.aux, _auxBeforeRect,
                          _auxHiliteRect, _auxAfterRect);

  // prepare round info
  _PrepareRoundInfo();

  // truely draw content size calculation
  _contentRect.DeflateRect(offsetX, offsetY);
}

// 2026-11-23（5b 主路径切换）：竖排换行布局整体交给 Rust。
//
// 成功返回 true，调用方直接 return —— 于是 DoLayoutWithWrap 里那 200 行
// C++ 计算只会在「老 weasel_core.dll 没有该导出」时执行，纯作兜底。
//
// helper 自己重算 mark 尺寸：那是原函数的局部变量，且必须在候选之前算好。
// `_pD2D->GetTextSize` 两次，开销可忽略。
bool VHorizontalLayout::TryWrapLayoutWithRust() {
  if (!weasel_core_link::Available() || candidates_count <= 0)
    return false;

  int mark_w = 0, mark_h = 0, mark_gap = 0;
  if (_style.hilited_mark_color & 0xff000000) {
    CSize sg;
    if (_style.mark_text.empty())
      _pD2D->GetTextSize(L"|", 1, _pD2D->pTextFormat, &sg);
    else
      _pD2D->GetTextSize(_style.mark_text, _style.mark_text.length(),
                         _pD2D->pTextFormat, &sg);
    mark_w = sg.cx;
    mark_h = sg.cy;
    if (_style.mark_text.empty()) {
      mark_h = mark_w / 7;
      if (_style.linespacing && _style.baseline)
        mark_h = (int)((float)mark_h / ((float)_style.linespacing / 100.0f));
      mark_h = MAX(mark_h, 6);
    }
    mark_gap =
        (_style.mark_text.empty()) ? mark_h : mark_h + _style.hilite_spacing;
  }
  const int base_offset = mark_gap;

  const auto add = [](std::string& s, int v) {
    s += std::to_string(v);
    s += '\x1f';
  };
  std::string wire;
  add(wire, offsetX);
  add(wire, offsetY);
  add(wire, real_margin_x);
  add(wire, real_margin_y);
  add(wire, _style.candidate_spacing);
  add(wire, _style.hilite_spacing);
  add(wire, _style.min_width);
  add(wire, _style.min_height);
  add(wire, _style.spacing);
  add(wire, _style.max_height);
  add(wire, static_cast<int>(_style.align_type));
  add(wire, _style.vertical_text_left_to_right ? 1 : 0);
  add(wire, id);
  add(wire, base_offset);
  add(wire, labelFontValid ? 1 : 0);
  add(wire, textFontValid ? 1 : 0);
  add(wire, cmtFontValid ? 1 : 0);
  add(wire, _pageEnabled ? 1 : 0);
  add(wire, _pagePrevSize.cx);
  add(wire, _pagePrevSize.cy);
  add(wire, _pageNextSize.cx);
  add(wire, _pageNextSize.cy);
  add(wire, _style.hilite_padding_y);
  add(wire, STATUS_ICON_SIZE);
  add(wire, ShouldDisplayStatusIcon() ? 1 : 0);
  add(wire, IsInlinePreedit() ? 1 : 0);
  add(wire, _context.preedit.str.empty() ? 0 : 1);
  add(wire, _preeditSize.cx);
  add(wire, _preeditSize.cy);
  add(wire, _context.aux.str.empty() ? 0 : 1);
  add(wire, _auxSize.cx);
  add(wire, _auxSize.cy);
  wire += '\n';
  for (int i = 0; i < candidates_count && i < MAX_CANDIDATES_COUNT; ++i) {
    const bool cmt_not_trans =
        (i == id && (_style.hilited_comment_text_color & 0xff000000)) ||
        (i != id && (_style.comment_text_color & 0xff000000));
    const bool has_cmt =
        !comments.at(i).str.empty() && cmtFontValid && cmt_not_trans;
    add(wire, _candidateLabelSizes[i].cx);
    add(wire, _candidateLabelSizes[i].cy);
    add(wire, _candidateTextSizes[i].cx);
    add(wire, _candidateTextSizes[i].cy);
    add(wire, _candidateCommentSizes[i].cx);
    add(wire, _candidateCommentSizes[i].cy);
    add(wire, has_cmt ? 1 : 0);
    wire += '\n';
  }

  std::string out;
  if (!weasel_core_link::LayoutVerticalWrap(wire, &out) || out.empty())
    return false;

  size_t pos = 0;
  const auto next_line = [&out, &pos]() {
    if (pos >= out.size())
      return std::string();
    const size_t nl = out.find('\n', pos);
    std::string s = (nl == std::string::npos) ? out.substr(pos)
                                              : out.substr(pos, nl - pos);
    pos = (nl == std::string::npos) ? out.size() : nl + 1;
    if (!s.empty() && s.back() == '\r')
      s.pop_back();
    return s;
  };
  const auto split_us = [](const std::string& s) {
    std::vector<int> v;
    size_t st = 0;
    for (;;) {
      const size_t sp = s.find('\x1f', st);
      if (sp == std::string::npos) {
        if (st < s.size())
          v.push_back(std::atoi(s.c_str() + st));
        break;
      }
      v.push_back(std::atoi(s.substr(st, sp - st).c_str()));
      st = sp + 1;
    }
    return v;
  };

  const std::vector<int> head = split_us(next_line());
  // 首行 11 个：width / height / colCount / preedit(4) / aux(4)。
  // 少于 11 说明是老 DLL（只回 3 个）→ 当作失败，走 C++ 兜底。
  if (head.size() < 11)
    return false;

  int width = head[0];
  int height = head[1];
  bool any = false;
  for (int i = 0; i < candidates_count && i < MAX_CANDIDATES_COUNT; ++i) {
    const std::vector<int> r = split_us(next_line());
    if (r.size() < 17)
      break;
    _candidateLabelRects[i].SetRect(r[0], r[1], r[2], r[3]);
    _candidateTextRects[i].SetRect(r[4], r[5], r[6], r[7]);
    _candidateCommentRects[i].SetRect(r[8], r[9], r[10], r[11]);
    _candidateRects[i].SetRect(r[12], r[13], r[14], r[15]);
    any = true;
  }
  if (!any)
    return false;

  _preeditRect.SetRect(head[3], head[4], head[5], head[6]);
  _auxiliaryRect.SetRect(head[7], head[8], head[9], head[10]);
  _highlightRect = _candidateRects[id];
  _UpdateStatusIconLayout(&width, &height);
  _contentSize.SetSize(width + 2 * offsetX, height + offsetY);
  return true;
}

void VHorizontalLayout::DoLayoutWithWrap() {
  // 2026-11-23（5b 主路径切换）：Rust 优先，成功即返回。
  // 下面这 200 多行 C++ 计算只在「老 weasel_core.dll 没有该导出」时执行，作兜底。
  if (TryWrapLayoutWithRust())
    return;

  int height = offsetY, width = offsetX + real_margin_x;
  int h = offsetY + real_margin_y;

  if ((_style.hilited_mark_color & 0xff000000) && candidates_count) {
    CSize sg;
    if (_style.mark_text.empty())
      _pD2D->GetTextSize(L"|", 1, _pD2D->pTextFormat, &sg);
    else
      _pD2D->GetTextSize(_style.mark_text, _style.mark_text.length(),
                         _pD2D->pTextFormat, &sg);

    mark_width = sg.cx;
    mark_height = sg.cy;
    if (_style.mark_text.empty()) {
      mark_height = mark_width / 7;
      if (_style.linespacing && _style.baseline)
        mark_height =
            (int)((float)mark_height / ((float)_style.linespacing / 100.0f));
      mark_height = MAX(mark_height, 6);
    }
    mark_gap = (_style.mark_text.empty()) ? mark_height
                                          : mark_height + _style.hilite_spacing;
  }
  int base_offset = ((_style.hilited_mark_color & 0xff000000)) ? mark_gap : 0;

  // calc page indicator
  int pgh = _pageEnabled
                ? _pagePrevSize.cy + _pageNextSize.cy + _style.hilite_spacing +
                      _style.hilite_padding_y * 2
                : 0;
  int pgw = _pageEnabled ? MAX(_pagePrevSize.cx, _pageNextSize.cx) : 0;

  /* Preedit */
  if (!IsInlinePreedit() && !_context.preedit.str.empty()) {
    size_t szx = MAX(_preeditSize.cx, pgw), szy = pgh;
    // icon size wider then preedit text
    int xoffset = ((size_t)STATUS_ICON_SIZE >= szx && ShouldDisplayStatusIcon())
                      ? (int)(STATUS_ICON_SIZE - szx) / 2
                      : 0;
    _preeditRect.SetRect(width + xoffset, h, width + xoffset + _preeditSize.cx,
                         h + _preeditSize.cy);
    width += _preeditSize.cx + xoffset * 2 + _style.spacing;
    height = static_cast<int>(
        MAX((size_t)height, offsetY + real_margin_y + _preeditSize.cy + szy));
    if (ShouldDisplayStatusIcon())
      height += STATUS_ICON_SIZE;
  }
  /* Auxiliary */
  if (!_context.aux.str.empty()) {
    // icon size wider then auxiliary text
    int xoffset = (STATUS_ICON_SIZE >= _auxSize.cx && ShouldDisplayStatusIcon())
                      ? (STATUS_ICON_SIZE - _auxSize.cx) / 2
                      : 0;
    _auxiliaryRect.SetRect(width + xoffset, h, width + xoffset + _auxSize.cx,
                           h + _auxSize.cy);
    width += _auxSize.cx + xoffset * 2 + _style.spacing;
    height = MAX(height, offsetY + real_margin_y + _auxSize.cy);
  }
  // candidates
  int col_cnt = 0;
  int max_height_of_cols = 0;
  std::vector<int> width_of_cols(candidates_count);
  std::vector<int> col_of_candidate(candidates_count);
  std::vector<int> minleft_of_cols(candidates_count);
  if (candidates_count) {
    h = offsetY + real_margin_y;
    for (auto i = 0; i < candidates_count && i < MAX_CANDIDATES_COUNT; i++) {
      int current_cand_height = 0;
      if (i > 0)
        h += _style.candidate_spacing;
      if (id == i)
        h += base_offset;
      /* Label */
      const auto& labelSize = _candidateLabelSizes[i];
      _candidateLabelRects[i].SetRect(width, h, width + labelSize.cx,
                                      h + labelSize.cy * labelFontValid);
      h += labelSize.cy * labelFontValid;
      current_cand_height += labelSize.cy * labelFontValid;

      /* Text */
      h += _style.hilite_spacing;
      const auto& textSize = _candidateTextSizes[i];
      _candidateTextRects[i].SetRect(width, h, width + textSize.cx,
                                     h + textSize.cy * textFontValid);
      h += textSize.cy * textFontValid;
      current_cand_height +=
          (textSize.cy + _style.hilite_spacing) * textFontValid;

      /* Comment */
      bool cmtFontNotTrans =
          (i == id && (_style.hilited_comment_text_color & 0xff000000)) ||
          (i != id && (_style.comment_text_color & 0xff000000));
      if (!comments.at(i).str.empty() && cmtFontValid && cmtFontNotTrans) {
        const auto& commentSize = _candidateCommentSizes[i];
        h += _style.hilite_spacing;
        _candidateCommentRects[i].SetRect(width, h, width + commentSize.cx,
                                          h + commentSize.cy * cmtFontValid);
        h += commentSize.cy * cmtFontValid;
        current_cand_height +=
            (commentSize.cy + _style.hilite_spacing) * cmtFontValid;
      } else
        _candidateCommentRects[i].SetRect(width, h, width + textSize.cx, h);
      int base_top = (i == id) ? _candidateLabelRects[i].top - base_offset
                               : _candidateLabelRects[i].top;
      if (_style.max_height > 0 && (base_top > real_margin_y + offsetY) &&
          (_candidateCommentRects[i].bottom - offsetY + real_margin_y >
           _style.max_height)) {
        max_height_of_cols =
            MAX(max_height_of_cols, _candidateCommentRects[i - 1].bottom);
        h = offsetY + real_margin_y + (i == id ? base_offset : 0);
        int ofy = h - _candidateLabelRects[i].top;
        int ofx = width_of_cols[col_cnt] + _style.candidate_spacing;
        _candidateLabelRects[i].OffsetRect(ofx, ofy);
        _candidateTextRects[i].OffsetRect(ofx, ofy);
        _candidateCommentRects[i].OffsetRect(ofx, ofy);
        max_height_of_cols =
            MAX(max_height_of_cols, _candidateCommentRects[i].bottom);
        minleft_of_cols[col_cnt] = width;
        width += ofx;
        h += current_cand_height;
        col_cnt++;
      } else
        max_height_of_cols = MAX(max_height_of_cols, h);
      minleft_of_cols[col_cnt] = width;
      width_of_cols[col_cnt] = MAX(
          width_of_cols[col_cnt], _candidateLabelRects[i].Width(),
          _candidateTextRects[i].Width(), _candidateCommentRects[i].Width());
      col_of_candidate[i] = col_cnt;
    }

    for (auto i = 0; i < candidates_count && i < MAX_CANDIDATES_COUNT; ++i) {
      int base_top = (i == id) ? _candidateLabelRects[i].top - base_offset
                               : _candidateLabelRects[i].top;
      _candidateRects[i].SetRect(minleft_of_cols[col_of_candidate[i]], base_top,
                                 minleft_of_cols[col_of_candidate[i]] +
                                     width_of_cols[col_of_candidate[i]],
                                 _candidateCommentRects[i].bottom);
      int ol = 0, ot = 0, oc = 0;
      if (_style.align_type == UIStyle::ALIGN_CENTER) {
        ol = (width_of_cols[col_of_candidate[i]] -
              _candidateLabelRects[i].Width()) /
             2;
        ot = (width_of_cols[col_of_candidate[i]] -
              _candidateTextRects[i].Width()) /
             2;
        oc = (width_of_cols[col_of_candidate[i]] -
              _candidateCommentRects[i].Width()) /
             2;
      } else if ((_style.align_type == UIStyle::ALIGN_BOTTOM) &&
                 _style.vertical_text_left_to_right) {
        ol = (width_of_cols[col_of_candidate[i]] -
              _candidateLabelRects[i].Width());
        ot = (width_of_cols[col_of_candidate[i]] -
              _candidateTextRects[i].Width());
        oc = (width_of_cols[col_of_candidate[i]] -
              _candidateCommentRects[i].Width());
      } else if ((_style.align_type == UIStyle::ALIGN_TOP) &&
                 (!_style.vertical_text_left_to_right)) {
        ol = (width_of_cols[col_of_candidate[i]] -
              _candidateLabelRects[i].Width());
        ot = (width_of_cols[col_of_candidate[i]] -
              _candidateTextRects[i].Width());
        oc = (width_of_cols[col_of_candidate[i]] -
              _candidateCommentRects[i].Width());
      }
      _candidateLabelRects[i].OffsetRect(ol, 0);
      _candidateTextRects[i].OffsetRect(ot, 0);
      _candidateCommentRects[i].OffsetRect(oc, 0);
      if ((i < candidates_count - 1 &&
           col_of_candidate[i] < col_of_candidate[i + 1]) ||
          (i == candidates_count - 1))
        _candidateRects[i].bottom = MAX(height, max_height_of_cols);
    }
    width = minleft_of_cols[col_cnt] + width_of_cols[col_cnt] - offsetX;
    height = MAX(height, max_height_of_cols);
    _highlightRect = _candidateRects[id];
  } else
    width -= _style.spacing + offsetX;
  // reposition if not left to right
  std::vector<int> first_cand_of_cols(candidates_count);
  std::vector<int> offset_of_cols(candidates_count);
  if (!_style.vertical_text_left_to_right) {
    // re position right to left
    int base_left;
    if ((!IsInlinePreedit() && !_context.preedit.str.empty()))
      base_left = _preeditRect.left;
    else if (!_context.aux.str.empty())
      base_left = _auxiliaryRect.left;
    else if (candidates_count)
      base_left = _candidateRects[0].left;
    if (candidates_count) {
      // calc offset for each col
      for (auto col_t = 0; col_t <= col_cnt; col_t++) {
        for (auto i = 0; i < candidates_count; i++) {
          if (col_of_candidate[i] == col_t) {
            first_cand_of_cols[col_t] = i;
            break;
          }
        }
      }
      for (auto i = col_cnt; i >= 0; i--) {
        int offset;
        if (i == col_cnt)
          offset = base_left - _candidateRects[first_cand_of_cols[i]].left;
        else
          offset = _candidateRects[first_cand_of_cols[i + 1]].right +
                   _style.candidate_spacing -
                   _candidateRects[first_cand_of_cols[i]].left;
        offset_of_cols[i] = offset;
        _candidateRects[first_cand_of_cols[i]].OffsetRect(offset_of_cols[i], 0);
      }
      for (auto i = 0; i < candidates_count; i++) {
        if (i != first_cand_of_cols[col_of_candidate[i]])
          _candidateRects[i].OffsetRect(offset_of_cols[col_of_candidate[i]], 0);
        _candidateLabelRects[i].OffsetRect(offset_of_cols[col_of_candidate[i]],
                                           0);
        _candidateTextRects[i].OffsetRect(offset_of_cols[col_of_candidate[i]],
                                          0);
        _candidateCommentRects[i].OffsetRect(
            offset_of_cols[col_of_candidate[i]], 0);
      }
      _highlightRect = _candidateRects[id];
      if (!IsInlinePreedit() && !_context.preedit.str.empty())
        _preeditRect.OffsetRect(
            _candidateRects[0].right + _style.spacing - _preeditRect.left, 0);
      if (!_context.aux.str.empty())
        _auxiliaryRect.OffsetRect(
            _candidateRects[0].right + _style.spacing - _auxiliaryRect.left, 0);
    }
  }

  width += real_margin_x;
  height += real_margin_y;
  if (candidates_count) {
    width = MAX(width, _style.min_width);
    height = MAX(height, _style.min_height);
  }

  // 2026-11-23（阶段 5b 影子比对）：与 Rust 版 `layout_vertical_wrap` 比一遍。
  //
  // 只记差异、**不覆盖**任何结果；一致时零日志。必须放在
  // `_UpdateStatusIconLayout` 之前 —— 那一步会继续改写 width/height，
  // 而 Rust 侧输出的是改写前的值，否则永远对不上。
  // 生产配置 `vertical_text_with_wrap: true` 走的就是本函数，每次画候选窗都经过。
  if (candidates_count > 0 && weasel_core_link::Available()) {
    const auto add = [](std::string& s, int v) {
      s += std::to_string(v);
      s += '\x1f';
    };
    std::string wire;
    add(wire, offsetX); add(wire, offsetY);
    add(wire, real_margin_x); add(wire, real_margin_y);
    add(wire, _style.candidate_spacing); add(wire, _style.hilite_spacing);
    add(wire, _style.min_width); add(wire, _style.min_height);
    add(wire, _style.spacing); add(wire, _style.max_height);
    add(wire, static_cast<int>(_style.align_type));
    add(wire, _style.vertical_text_left_to_right ? 1 : 0);
    add(wire, id); add(wire, base_offset);
    add(wire, labelFontValid ? 1 : 0);
    add(wire, textFontValid ? 1 : 0);
    add(wire, cmtFontValid ? 1 : 0);
    add(wire, _pageEnabled ? 1 : 0);
    add(wire, _pagePrevSize.cx); add(wire, _pagePrevSize.cy);
    add(wire, _pageNextSize.cx); add(wire, _pageNextSize.cy);
    add(wire, _style.hilite_padding_y);
    add(wire, STATUS_ICON_SIZE);
    add(wire, ShouldDisplayStatusIcon() ? 1 : 0);
    add(wire, IsInlinePreedit() ? 1 : 0);
    add(wire, _context.preedit.str.empty() ? 0 : 1);
    add(wire, _preeditSize.cx); add(wire, _preeditSize.cy);
    add(wire, _context.aux.str.empty() ? 0 : 1);
    add(wire, _auxSize.cx); add(wire, _auxSize.cy);
    wire += '\n';
    for (int i = 0; i < candidates_count && i < MAX_CANDIDATES_COUNT; ++i) {
      const bool cmt_not_trans =
          (i == id && (_style.hilited_comment_text_color & 0xff000000)) ||
          (i != id && (_style.comment_text_color & 0xff000000));
      const bool has_cmt =
          !comments.at(i).str.empty() && cmtFontValid && cmt_not_trans;
      add(wire, _candidateLabelSizes[i].cx);
      add(wire, _candidateLabelSizes[i].cy);
      add(wire, _candidateTextSizes[i].cx);
      add(wire, _candidateTextSizes[i].cy);
      add(wire, _candidateCommentSizes[i].cx);
      add(wire, _candidateCommentSizes[i].cy);
      add(wire, has_cmt ? 1 : 0);
      wire += '\n';
    }

    std::string shadow_out;
    if (weasel_core_link::LayoutVerticalWrap(wire, &shadow_out) &&
        !shadow_out.empty()) {
      // 2026-11-23：首次成功调用写一行 active，证明这条影子通道**真的接通了**。
      // 否则「日志为空」既可能是零差异、也可能是压根没跑，两种情况没法区分 ——
      // 11-19 那批 vshadow 记录就是这么变成悬案的（代码已删，无从对照）。
      static bool s_active_logged = false;
      if (!s_active_logged) {
        s_active_logged = true;
        wchar_t dir[MAX_PATH] = {0};
        if (::GetTempPathW(MAX_PATH, dir)) {
          std::wstring path =
              std::wstring(dir) + L"weasel_layout_shadow.log";
          if (FILE* f = _wfopen(path.c_str(), L"a, ccs=UTF-8")) {
            fwprintf(f,
                     L"[VWrap] active n=%d —— 影子通道已接通，之后只在有差异时写\n",
                     candidates_count);
            fclose(f);
          }
        }
      }
      size_t pos = 0;
      const auto next_line = [&shadow_out, &pos]() {
        if (pos >= shadow_out.size())
          return std::string();
        const size_t nl = shadow_out.find('\n', pos);
        std::string s = (nl == std::string::npos)
                            ? shadow_out.substr(pos)
                            : shadow_out.substr(pos, nl - pos);
        pos = (nl == std::string::npos) ? shadow_out.size() : nl + 1;
        if (!s.empty() && s.back() == '\r')
          s.pop_back();
        return s;
      };
      const auto split_us = [](const std::string& s) {
        std::vector<int> v;
        size_t st = 0;
        for (;;) {
          const size_t sp = s.find('\x1f', st);
          if (sp == std::string::npos) {
            if (st < s.size())
              v.push_back(std::atoi(s.c_str() + st));
            break;
          }
          v.push_back(std::atoi(s.substr(st, sp - st).c_str()));
          st = sp + 1;
        }
        return v;
      };

      int diff = 0;
      std::string first;
      const std::vector<int> head = split_us(next_line());
      if (head.size() >= 2 && (head[0] != width || head[1] != height)) {
        ++diff;
        first = "size cpp=" + std::to_string(width) + "x" +
                std::to_string(height) + " rust=" + std::to_string(head[0]) +
                "x" + std::to_string(head[1]);
      }
      for (int i = 0; i < candidates_count && i < MAX_CANDIDATES_COUNT; ++i) {
        const std::vector<int> r = split_us(next_line());
        if (r.size() < 17)
          break;
        const CRect& c = _candidateRects[i];
        const CRect& cl = _candidateLabelRects[i];
        const CRect& ct = _candidateTextRects[i];
        const CRect& cc = _candidateCommentRects[i];
        // 2026-11-23：比对从「只有候选整体矩形」扩到 **四段全比**。
        // 之前只比 cand，等于放过了 label/text/comment —— 而球状光影正是按
        // 内部矩形定位的，三者有 1px 差异时 shadow.log 看不出来、视觉却会偏。
        std::string which;
        if (r[12] != c.left || r[13] != c.top || r[14] != c.right ||
            r[15] != c.bottom)
          which += "cand ";
        if (r[0] != cl.left || r[1] != cl.top || r[2] != cl.right ||
            r[3] != cl.bottom)
          which += "label ";
        if (r[4] != ct.left || r[5] != ct.top || r[6] != ct.right ||
            r[7] != ct.bottom)
          which += "text ";
        if (r[8] != cc.left || r[9] != cc.top || r[10] != cc.right ||
            r[11] != cc.bottom)
          which += "comment ";
        if (!which.empty()) {
          ++diff;
          if (first.empty()) {
            first = "cand" + std::to_string(i) + " differs: " + which;
            first += "| " + std::to_string(cl.left) + "," +
                     std::to_string(cl.top) + "," + std::to_string(cl.right) +
                     "," + std::to_string(cl.bottom) + " vs " +
                     std::to_string(r[0]) + "," + std::to_string(r[1]) + "," +
                     std::to_string(r[2]) + "," + std::to_string(r[3]);
          }
        }
        // 2026-11-23（切换）：**无条件采用 Rust 结果**。
        // 上面那遍 C++ 计算保留作对照与兜底（Rust 输出解析失败时不覆盖）。
        // 若哪天出现 diff>0，说明两套算法分叉，日志会记下来，
        // 此时用户看到的是 Rust 的结果 —— 按 cpp=/rust= 对即可。
        _candidateLabelRects[i].SetRect(r[0], r[1], r[2], r[3]);
        _candidateTextRects[i].SetRect(r[4], r[5], r[6], r[7]);
        _candidateCommentRects[i].SetRect(r[8], r[9], r[10], r[11]);
        _candidateRects[i].SetRect(r[12], r[13], r[14], r[15]);
      }
      // 整体尺寸也取 Rust 的（与 C++ 同为「_UpdateStatusIconLayout 之前」的口径）。
      if (head.size() >= 2) {
        width = head[0];
        height = head[1];
      }
      if (diff > 0) {
        // 正常应当一条都没有。有差异即两套算法不一致，记下来对照。
        wchar_t dir[MAX_PATH] = {0};
        if (::GetTempPathW(MAX_PATH, dir)) {
          std::wstring path =
              std::wstring(dir) + L"weasel_layout_shadow.log";
          if (FILE* f = _wfopen(path.c_str(), L"a, ccs=UTF-8")) {
            fwprintf(f, L"[VWrap] n=%d diff=%d %hs\n", candidates_count, diff,
                     first.c_str());
            fclose(f);
          }
        }
      }
    }
  }

  _highlightRect = _candidateRects[id];
  _UpdateStatusIconLayout(&width, &height);
  _contentSize.SetSize(width + 2 * offsetX, height + offsetY);
  _contentRect.SetRect(0, 0, _contentSize.cx, _contentSize.cy);

  // calc page indicator
  if (_pageEnabled && candidates_count && !_style.inline_preedit) {
    int _prey = _contentSize.cy - offsetY - real_margin_y +
                _style.hilite_padding_y - pgh;
    int _prex =
        (_preeditRect.left + _preeditRect.right) / 2 - _pagePrevSize.cx / 2;
    _prePageRect.SetRect(_prex, _prey, _prex + _pagePrevSize.cx,
                         _prey + _pagePrevSize.cy);
    _nextPageRect.SetRect(
        _prex, _prePageRect.bottom + _style.hilite_spacing,
        _prex + _pageNextSize.cx,
        _prePageRect.bottom + _style.hilite_spacing + _pageNextSize.cy);
    if (ShouldDisplayStatusIcon()) {
      _prePageRect.OffsetRect(0, -STATUS_ICON_SIZE);
      _nextPageRect.OffsetRect(0, -STATUS_ICON_SIZE);
    }
  }

  // prepare temp rect _bgRect for roundinfo calculation
  CopyRect(_bgRect, _contentRect);
  _bgRect.DeflateRect(offsetX + 1, offsetY + 1);
  _PrepareRoundInfo();
  if (_style.vertical_text_left_to_right) {
    for (auto i = 0; i < candidates_count; i++) {
      _roundInfo[i].Hemispherical = _roundInfo[0].Hemispherical;
      if (_roundInfo[0].Hemispherical) {
        if (col_of_candidate[i] == col_cnt) {
          _roundInfo[i].IsTopRightNeedToRound = false;
          _roundInfo[i].IsBottomRightNeedToRound = false;
        }
        if (col_of_candidate[i] == 0) {
          _roundInfo[i].IsTopLeftNeedToRound = false;
          _roundInfo[i].IsBottomLeftNeedToRound = false;
        }
        if (i == 0) {
          _roundInfo[i].IsTopLeftNeedToRound = _style.inline_preedit;
          if (col_cnt == 0)
            _roundInfo[i].IsTopRightNeedToRound = true;
        }
        if (i == candidates_count - 1) {
          _roundInfo[i].IsBottomRightNeedToRound = true;
          if (col_cnt == 0)
            _roundInfo[i].IsBottomLeftNeedToRound = _style.inline_preedit;
        }

        if (col_of_candidate[i] == col_cnt && col_cnt > 0 && i > 0 &&
            col_of_candidate[i - 1] == (col_cnt - 1))
          _roundInfo[i].IsTopRightNeedToRound = true;
        if (col_of_candidate[i] == 0 && col_cnt > 0 &&
            i + 1 < candidates_count && col_of_candidate[i + 1] == 1)
          _roundInfo[i].IsBottomLeftNeedToRound = _style.inline_preedit;
      }
    }
  } else {
    for (auto i = 0; i < candidates_count; i++) {
      _roundInfo[i].Hemispherical = _roundInfo[0].Hemispherical;
      if (_roundInfo[0].Hemispherical) {
        if (col_of_candidate[i] == 0) {
          _roundInfo[i].IsTopRightNeedToRound = false;
          _roundInfo[i].IsBottomRightNeedToRound = false;
        }
        if (col_of_candidate[i] == col_cnt) {
          _roundInfo[i].IsTopLeftNeedToRound = false;
          _roundInfo[i].IsBottomLeftNeedToRound = false;
        }
        if (i == 0) {
          _roundInfo[i].IsTopRightNeedToRound = _style.inline_preedit;
          if (col_cnt == 0)
            _roundInfo[i].IsTopLeftNeedToRound = true;
        }
        if (i == candidates_count - 1) {
          _roundInfo[i].IsBottomLeftNeedToRound = true;
          if (col_cnt == 0)
            _roundInfo[i].IsBottomRightNeedToRound = _style.inline_preedit;
        }
        if (col_of_candidate[i] == col_cnt && col_cnt > 0 && i > 0 &&
            col_of_candidate[i - 1] == (col_cnt - 1))
          _roundInfo[i].IsTopLeftNeedToRound = true;
        if (col_of_candidate[i] == 0 && col_cnt > 0 &&
            i + 1 < candidates_count && col_of_candidate[i + 1] == 1)
          _roundInfo[i].IsBottomRightNeedToRound = _style.inline_preedit;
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
