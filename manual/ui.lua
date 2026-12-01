-- {{< ui key >}}: a label of the interface, in the language of the book, from
-- the catalogue of the client. An unknown key stops the rendering: the text
-- never names a control the screen does not show.
-- {{< mark 3 >}}: the numbered mark of a screenshot (shots/overlay.ts).
local catalog

local function labels(lang)
  if catalog == nil then
    local path = "../../design_system/design-system/src/i18n/catalog.json"
    local file = io.open(path, "r") or error("ui: no catalogue " .. path)
    catalog = quarto.json.decode(file:read("a"))
    file:close()
  end
  return catalog[lang] or error("ui: no language " .. lang)
end

local COLOUR = "#a3006f" -- shots/overlay.ts and theme.scss use the same

return {
  ["ui"] = function(args, _, meta)
    local key = pandoc.utils.stringify(args[1])
    local lang = pandoc.utils.stringify(meta.lang or "en")
    local label = labels(lang)[key] or error("ui: unknown key " .. key)
    -- Labels may end with the colon or the spaces of their form.
    label = label:gsub("%s*:?%s*$", "")
    return pandoc.Strong(pandoc.Inlines(pandoc.Str(label)))
  end,
  ["mark"] = function(args)
    local n = pandoc.utils.stringify(args[1])
    if quarto.doc.is_format("typst") then
      return pandoc.RawInline("typst", "#box(width: 11pt, height: 11pt, baseline: -1pt, radius: 5.5pt, fill: rgb(\"" ..
        COLOUR .. "\"), align(center + horizon, text(size: 7.5pt, weight: \"bold\", fill: white)[" .. n .. "]))#h(4pt, weak: true)")
    end
    return pandoc.RawInline("html", '<span class="am-mark">' .. n .. "</span>")
  end,
}
