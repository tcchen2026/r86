package r86chip

import chisel3._
import chisel3.util._

// Layout of one cache: 32-byte lines, 2^setBits sets, two ways. A tag row
// holds one field per way: (present, tag). Native bit 31 is never cached.
case class CacheShape(setBits: Int) {
  require(setBits >= 3 && setBits <= 15)
  val tagBits = 26 - setBits
  val field = tagBits + 1
  val rowBits = 2 * field
  val slotBits = setBits + 3
  def index(a: UInt): UInt = a(4 + setBits, 5)
  def tag(a: UInt): UInt = a(30, 5 + setBits)
  def slot(a: UInt): UInt = a(4 + setBits, 2)
  def way(row: UInt, w: Int): UInt = row(w * field + field - 1, w * field)
  def present(f: UInt): Bool = f(field - 1)
  def tagOf(f: UInt): UInt = f(tagBits - 1, 0)
  def holds(row: UInt, w: Int, t: UInt): Bool = present(way(row, w)) && tagOf(way(row, w)) === t
  def put(row: UInt, w: Bool, f: UInt): UInt = Mux(w, Cat(f, way(row, 0)), Cat(way(row, 1), f))
}

class CacheStoreIO(shape: CacheShape, lanes: Int) extends Bundle {
  // Read: present an address now; the outputs describe it on the next clock.
  val read_addr = Input(UInt(32.W))
  val addr = Output(UInt(32.W))
  val row = Output(UInt(shape.rowBits.W))
  val hit = Output(Bool())
  val way = Output(Bool())
  val word = Output(UInt(32.W))
  val words = Output(Vec(2, UInt(32.W)))
  val sweeping = Output(Bool())
  // Committed data store to a native line. Only the instruction side
  // listens. The data side already writes the byte lanes in place.
  val snoop = Input(Bool())
  val snoop_line = Input(UInt(27.W))
  val row_write = Input(Bool())
  val row_index = Input(UInt(shape.setBits.W))
  val row_value = Input(UInt(shape.rowBits.W))
  // One enable per byte lane (or one for the whole word when lanes is 1).
  val word_enable = Input(UInt(lanes.W))
  val word_way = Input(Bool())
  val word_slot = Input(UInt(shape.slotBits.W))
  val word_data = Input(UInt(32.W))
}

// Tags are ordinary present bits and physical tags. Reset is the only
// sweep. A second read port on I tags checks committed stores without
// competing with fetch. On a match we drop the set. Both copies get the
// same refill, so the probe can only overestimate what is still resident.
class CacheStore(shape: CacheShape, lanes: Int) extends Module {
  require(lanes == 1 || lanes == 4)
  val io = IO(new CacheStoreIO(shape, lanes))
  val tags = Module(new BlockRam(shape.setBits, shape.rowBits))
  val width = 32 / lanes
  val read = RegNext(io.read_addr)
  val sweep = RegInit(true.B)
  val cursor = RegInit(0.U(shape.setBits.W))
  when(sweep) {
    cursor := cursor + 1.U
    when(cursor.andR) { sweep := false.B }
  }

  val writing = sweep || io.row_write
  val index = Mux(sweep, cursor, io.row_index)
  val value = Mux(sweep, 0.U, io.row_value)
  val kill = WireDefault(false.B)
  val killIndex = WireDefault(0.U(shape.setBits.W))
  if (lanes == 1) {
    val mirror = Module(new BlockRam(shape.setBits, shape.rowBits))
    mirror.io.clk := clock
    mirror.io.read_addr := io.snoop_line(shape.setBits - 1, 0)
    mirror.io.write_enable := writing
    mirror.io.write_addr := index
    mirror.io.write_data := value
    val line = RegNext(io.snoop_line)
    val probe = RegNext(io.snoop, false.B)
    val t = line(25, shape.setBits)
    val row = mirror.io.read_data
    kill := probe && (shape.holds(row, 0, t) || shape.holds(row, 1, t))
    killIndex := line(shape.setBits - 1, 0)
  }
  // No stores during reset or a refill. The sequencer samples a row only
  // after two quiet edges, by which time the last snoop has retired.
  val wr = writing || kill
  val wa = Mux(kill, killIndex, index)
  tags.io.clk := clock
  tags.io.read_addr := shape.index(io.read_addr)
  tags.io.write_enable := wr
  tags.io.write_addr := wa
  tags.io.write_data := Mux(kill, 0.U, value)
  // Never accept the RAM's unspecified read-during-write result.
  val collides = RegNext(wr && wa === shape.index(io.read_addr), true.B)
  val words = (0 until 2).map { w =>
    Cat((0 until lanes).reverse.map { n =>
      val ram = Module(new BlockRam(shape.slotBits, width))
      ram.io.clk := clock
      ram.io.read_addr := shape.slot(io.read_addr)
      ram.io.write_enable := io.word_enable(n) && (io.word_way === (w == 1).B)
      ram.io.write_addr := io.word_slot
      ram.io.write_data := io.word_data(width * n + width - 1, width * n)
      ram.io.read_data
    })
  }
  val row = tags.io.read_data
  val hits = (0 until 2).map(w => !collides && shape.holds(row, w, shape.tag(read)))
  io.addr := read
  io.row := row
  io.hit := hits(0) || hits(1)
  io.way := hits(1)
  io.words := VecInit(words)
  io.word := Mux(hits(1), words(1), words(0))
  io.sweeping := sweep
}
