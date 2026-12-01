-- The explanations under a figure: one item per mark, which is its bullet.
local function starts_with_mark(item)
  local first = item[1] and item[1].content and item[1].content[1]
  while first ~= nil and first.t == "Span" do first = first.content[1] end
  return first ~= nil and first.t == "RawInline" and (first.text:find("am%-mark") or first.text:find("#box%(width")) ~= nil
end

function BulletList(list)
  for _, item in ipairs(list.content) do
    if not starts_with_mark(item) then return nil end
  end
  if quarto.doc.is_format("typst") then
    return {
      pandoc.RawBlock("typst", "#[\n#set par(hanging-indent: 15pt)\n#set list(marker: none, indent: 0pt, body-indent: 0pt, spacing: 0.9em)"),
      list,
      pandoc.RawBlock("typst", "]"),
    }
  end
  return pandoc.Div(list, pandoc.Attr("", { "am-legend" }))
end
