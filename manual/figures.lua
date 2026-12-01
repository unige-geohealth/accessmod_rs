-- Screenshots are shown at one scale, so marks and text have the same size in
-- every figure: 1 CSS pixel of the interface is 1 px on the site (bounded by
-- the column) and half a point in the PDF (bounded by the page).
local PAGE_PX = 850 -- width of the PDF text block, in interface pixels

function Image(img)
  local file = io.open((img.src:gsub("%.png$", ".json")), "r")
  if file == nil then return nil end
  local shot = quarto.json.decode(file:read("a"))
  file:close()
  if quarto.doc.is_format("typst") then
    img.attributes.width = math.floor(100 * math.min(1, shot.width / PAGE_PX)) .. "%"
  else
    img.attributes.width = tostring(shot.width)
  end
  img.classes:insert("am-shot")
  return img
end

-- Columns read from the left, in the PDF too.
function Table(tbl)
  for i, spec in ipairs(tbl.colspecs) do
    if spec[1] == "AlignDefault" then tbl.colspecs[i] = { "AlignLeft", spec[2] } end
  end
  return tbl
end
