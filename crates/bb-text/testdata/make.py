# Makes the small fonts here (boxes, whose sizes tell the fonts and glyphs apart). It needs fontTools
# and brotli: python3 make.py <directory>
import sys
from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.ttLib import TTFont
out = sys.argv[1]
def box(w,h,holes=0):
    p=TTGlyphPen(None)
    p.moveTo((0,0)); p.lineTo((0,h)); p.lineTo((w,h)); p.lineTo((w,0)); p.closePath()
    if holes:
        p.moveTo((w//4,h//4)); p.qCurveTo((w//2,h),(3*w//4,h//4)); p.closePath()
    return p.glyph()
def comp(a,b):
    g={'one':None,'b':None}
    p=TTGlyphPen(g); p.addComponent(a,(1,0,0,1,0,0)); p.addComponent(b,(0.5,0,0,0.5,100,200)); return p.glyph()
def font(name, adv):
    fb=FontBuilder(1000,isTTF=True)
    order=['.notdef','space','one','b','pair']
    fb.setupGlyphOrder(order)
    fb.setupCharacterMap({32:'space',0x41:'one',0x42:'b',0x43:'pair'})
    fb.setupGlyf({'.notdef':box(100,100),'space':TTGlyphPen(None).glyph(),'one':box(adv-100,700),'b':box(adv-100,500,1),'pair':comp('one','b')})
    fb.setupHorizontalMetrics({'.notdef':(200,0),'space':(500,0),'one':(adv,0),'b':(adv,0),'pair':(adv,0)})
    fb.setupHorizontalHeader(ascent=800,descent=-200)
    fb.setupNameTable({'familyName':name,'styleName':'Regular','fullName':name,'psName':name.replace(' ','')})
    fb.setupOS2(sTypoAscender=800,sTypoDescender=-200,sTypoLineGap=0,usWinAscent=800,usWinDescent=200)
    fb.setupPost()
    fb.font['head'].created=fb.font['head'].modified=0
    fb.font.recalcTimestamp=False
    return fb
fb=font('Boxes',600); fb.save(out+'/boxes.ttf')
f=TTFont(out+'/boxes.ttf',recalcTimestamp=False); f.flavor='woff2'; f.save(out+'/boxes.woff2')
f=TTFont(out+'/boxes.ttf',recalcTimestamp=False); f.flavor='woff'; f.save(out+'/boxes.woff')
# A variable one: its weight axis makes 'A' (and its advance) wider.
fb=font('Var Boxes',600)
fb.setupFvar([('wght',100,400,900,'Weight')],[])
from fontTools.ttLib.tables.TupleVariation import TupleVariation
def v(n,dx,adv): # points of the glyph, then the 4 phantom points
    return n,[TupleVariation({'wght':(0,1.0,1.0)},[(0,0),(0,0),(dx,0),(dx,0),(0,0),(adv,0),(0,0),(0,0)])]
fb.setupGvar(dict([v('one',400,400)]))
fb.save(out+'/var.ttf')
f=TTFont(out+'/var.ttf',recalcTimestamp=False); f.flavor='woff2'; f.save(out+'/var.woff2')
