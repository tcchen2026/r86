package r86chip

import chisel3._
import chisel3.util._

// Each set contains two to four 32-byte lines. A tag row
// holds one field per way: (present, tag). Native bit 31 is never cached.
case class CacheShape(setBits: Int, ways: Int = 4) {
  require(ways == 2 || ways == 3 || ways == 4)
  val wayBits = log2Ceil(ways)
  require(setBits >= 3 && setBits <= 15)
  val tagBits = 26 - setBits
  val field = tagBits + 1
  val rowBits = ways * field
  val slotBits = setBits + 3
  def index(a: UInt): UInt = a(4 + setBits, 5)
  def tag(a: UInt): UInt = a(30, 5 + setBits)
  def slot(a: UInt): UInt = a(4 + setBits, 2)
  def way(row: UInt, w: Int): UInt = row(w * field + field - 1, w * field)
  def present(f: UInt): Bool = f(field - 1)
  def tagOf(f: UInt): UInt = f(tagBits - 1, 0)
}

class CacheStoreIO(shape: CacheShape, lanes: Int) extends Bundle {
  // Read: present an address now; the outputs describe it on the next clock.
  val read_addr = Input(UInt(32.W))
  val concurrent_words = Input(Bool())
  val addr = Output(UInt(32.W))
  val row = Output(UInt(shape.rowBits.W))
  val hit = Output(Bool())
  val use = Input(Bool())
  val victim = Output(UInt(shape.wayBits.W))
  val word = Output(UInt(32.W))
  val words = Output(Vec(shape.ways, UInt(32.W)))
  val words_valid = Output(Bool())
  val hits = Output(UInt(shape.ways.W))
  val way = Output(UInt(shape.wayBits.W))
  val sweeping = Output(Bool())
  // Committed data store to a native line. Only the instruction side
  // listens. The data side already writes the byte lanes in place.
  val snoop = Input(Bool())
  val snoop_line = Input(UInt(27.W))
  val row_write = Input(Bool())
  val row_index = Input(UInt(shape.setBits.W))
  val row_value = Input(UInt(shape.field.W))
  // One enable per byte lane (or one for the whole word when lanes is 1).
  val word_enable = Input(UInt(lanes.W))
  // For instruction fills, present the row one cycle before data.
  val word_way = Input(UInt(shape.wayBits.W))
  val word_slot = Input(UInt(shape.slotBits.W))
  val word_data = Input(UInt(32.W))
}

// Each way has its own tag RAM. A fill writes one way and a snoop
// drops only the ways that may hold the line. The mirror cannot grant
// a hit. Every lookup uses the full valid bit and physical tag.
class CacheStore(shape: CacheShape, lanes: Int) extends Module {
  require(lanes == 1 || lanes == 4)
  val io = IO(new CacheStoreIO(shape, lanes))
  val ways = 0 until shape.ways
  val width = 32 / lanes
  val read = RegNext(io.read_addr)
  val sweep = RegInit(true.B)
  val cursor = RegInit(0.U(shape.setBits.W))
  when(sweep) {
    cursor := cursor + 1.U
    when(cursor.andR) { sweep := false.B }
  }

  // During a sweep or a fill the core cannot commit stores. After a
  // snoop the sequencer waits for two quiet edges before reading tags.
  val snoopLine = RegNext(io.snoop_line)
  val snoop = RegNext(io.snoop, false.B)
  val writeIndex = Mux(sweep, cursor, Mux(io.row_write, io.row_index,
    snoopLine(shape.setBits - 1, 0)))
  val value = Mux(io.row_write, io.row_value, 0.U)
  val selected = ways.map(w => io.word_way === w.U)
  // Short tables fit all ways in one block. A fill has exclusive
  // access for several cycles, so it can merge the old mirror row.
  val packed = lanes == 1 && shape.ways >= 3 && shape.setBits <= 9
  require(shape.ways != 3 || packed)
  val compactMirror = if (packed) {
    val mirror = Module(new BlockRam(shape.setBits, 9 * shape.ways))
    mirror.io.clk := clock
    mirror.io.read_addr := Mux(io.snoop, io.snoop_line(shape.setBits - 1, 0), io.row_index)
    val old = mirror.io.read_data.asTypeOf(Vec(shape.ways, UInt(9.W)))
    mirror.io.write_enable := sweep || io.row_write
    mirror.read_enable := !mirror.io.write_enable
    mirror.io.write_addr := writeIndex
    mirror.io.write_data := Mux(sweep, 0.U,
      VecInit(ways.map(w => Mux(selected(w), value(8, 0), old(w)))).asUInt)
    Some(old)
  } else None
  val fields = ways.map { w =>
    val fill = io.row_write && selected(w)
    val kill = if (packed) {
      snoop && compactMirror.get(w) === snoopLine(shape.setBits + 8, shape.setBits)
    } else if (lanes == 1) {
      // At 2048 sets, nine bits distinguish every line of 32 MiB.
      // A larger RAM or a smaller cache can cause an extra invalidation.
      val mirror = Module(new BlockRam(shape.setBits, 9))
      mirror.io.clk := clock
      mirror.io.read_addr := io.snoop_line(shape.setBits - 1, 0)
      mirror.io.write_enable := sweep || fill
      mirror.read_enable := !mirror.io.write_enable
      mirror.io.write_addr := writeIndex
      mirror.io.write_data := value(8, 0)
      snoop && mirror.io.read_data === snoopLine(shape.setBits + 8, shape.setBits)
    } else false.B
    val ram = Module(new BlockRam(shape.setBits, shape.field))
    ram.io.clk := clock
    ram.io.read_addr := shape.index(io.read_addr)
    ram.io.write_enable := sweep || fill || kill
    ram.read_enable := !ram.io.write_enable || (if (lanes == 1) ram.separate else false.B)
    ram.io.write_addr := writeIndex
    ram.io.write_data := value
    // I snoops may block a fetch. D tags change only during reset or fill.
    val field = ram.io.read_data
    Cat(ram.read_valid && shape.present(field), shape.tagOf(field))
  }
  val ports = ways.map { w =>
    // The I set is known before tag lookup chooses the victim. A D
    // transfer or an immediate RAM response can start on the next edge.
    val slot = if (lanes == 1) {
      val row = RegNext(io.word_slot(shape.slotBits - 1, 3))
      Cat(row, io.word_slot(2, 0))
    } else io.word_slot
    (0 until lanes).reverse.map { n =>
      val ram = Module(new BlockRam(shape.slotBits, width))
      ram.io.clk := clock
      // Each D byte lane has an independent address. For an unaligned
      // load, lanes below the starting byte come from the following
      // beat of this line. Cross-line accesses still use WordAccess.
      val readSlot = shape.slot(io.read_addr)
      ram.io.read_addr := (if (lanes == 1 || n == 3) readSlot else
        Cat(readSlot(shape.slotBits - 1, 3), readSlot(2, 0) + (io.read_addr(1, 0) > n.U)))
      ram.io.write_enable := io.word_enable(n) && selected(w)
      ram.read_enable := !ram.io.write_enable || io.concurrent_words
      ram.io.write_addr := slot
      ram.io.write_data := io.word_data(width * n + width - 1, width * n)
      ram
    }
  }
  val words = ports.map(w => Cat(w.map(_.io.read_data)))
  io.words_valid := ports.flatten.map(_.read_valid).reduce(_ && _)
  val hits = fields.map(f => shape.present(f) && shape.tagOf(f) === shape.tag(read))
  io.addr := read
  io.row := Cat(fields.reverse)
  io.hit := hits.reduce(_ || _)
  io.hits := VecInit(hits).asUInt
  io.way := OHToUInt(hits)
  io.words := VecInit(words)
  io.word := Mux1H(hits, words)
  io.sweeping := sweep

  // Hits point each tree bit away from the way in use. Separate bit
  // arrays accept back-to-back hits without a read-modify-write.
  // A victim is used only for a full set, so fills initialize every bit.
  // Fills exclude hits. Select the way and set from the sequencer's
  // fill pulse so that a late redirect only gates the write enable.
  val touched = Mux(io.row_write, io.word_way, io.way)
  def other(enable: Bool, side: Bool): Bool = {
    val bits = Module(new BlockRam(shape.setBits, 1))
    bits.io.clk := clock
    bits.io.read_addr := io.row_index
    // The sequencer spends a clock presenting the set before it reads
    // the victim. Register the hint to keep redirects off the RAM port.
    bits.io.write_enable := RegNext((io.use || io.row_write) && enable, false.B)
    bits.read_enable := !bits.io.write_enable
    bits.io.write_addr := RegNext(Mux(io.row_write, io.row_index, shape.index(read)))
    bits.io.write_data := RegNext(!side)
    bits.io.read_data(0)
  }
  val victim = if (shape.ways == 2) {
    other(true.B, touched(0)).asUInt
  } else if (packed) {
    // Forward the last written row when the next lookup collided.
    val bits = Module(new BlockRam(shape.setBits, 3))
    bits.io.clk := clock
    bits.io.read_addr := shape.index(io.read_addr)
    bits.io.write_addr := Mux(sweep, cursor, Mux(io.row_write, io.row_index, shape.index(read)))
    val collision = RegNext(bits.io.write_enable && bits.io.write_addr === bits.io.read_addr, false.B)
    // Skip a hint when another set in the same physical row blocked this read.
    bits.io.write_enable := sweep || io.row_write || (io.use && (bits.read_valid || collision))
    bits.read_enable := !bits.io.write_enable || bits.separate
    val old = Mux(collision, RegNext(bits.io.write_data), bits.io.read_data)
    if (shape.ways == 3) {
      // Each bit says the lower numbered way was used more recently.
      // The victim lost both of its pairwise comparisons.
      def newer(a: Int, b: Int, prev: Bool): Bool =
        touched === a.U || (touched =/= b.U && prev)
      bits.io.write_data := Mux(sweep, 0.U,
        Cat(newer(1, 2, old(2)), newer(0, 2, old(1)), newer(0, 1, old(0))))
      Mux(!old(0) && !old(1), 0.U, Mux(old(0) && !old(2), 1.U, 2.U))
    } else {
      val leaf = touched(0) ^ io.row_write
      bits.io.write_data := Mux(sweep, 0.U,
        Cat(Mux(touched(1), leaf, old(2)), Mux(touched(1), old(1), leaf), !touched(1)))
      Cat(old(0), Mux(old(0), old(2), old(1)))
    }
  } else {
    val pair = other(true.B, touched(1))
    // Protect the other line in a pair against streaming instruction
    // fills. The new line wins the root but loses within the pair.
    val leaf = if (lanes == 1) touched(0) ^ io.row_write else touched(0)
    val lo = other(!touched(1), leaf)
    val hi = other(touched(1), leaf)
    Cat(pair, Mux(pair, hi, lo))
  }
  val present = VecInit(fields.map(shape.present)).asUInt
  io.victim := Mux(present.andR, victim, PriorityEncoder(~present))
}
