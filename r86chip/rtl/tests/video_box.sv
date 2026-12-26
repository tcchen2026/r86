// Simulation only. Count from the first rising edge out of reset. Observe
// committed stores at the cache input, including split accesses.
module video_box(
    input clock, reset, valid,
    input [29:0] word_addr,
    input [31:0] data,
    input [3:0] strobes
);
  import "DPI-C" function void video_store(
      input longint unsigned tick,
      input int unsigned address, value, mask);
  longint unsigned cycles;
  always @(posedge clock) begin
    if (reset) cycles <= 0;
    else begin
      cycles <= cycles + 1;
      if (valid) video_store(cycles + 1, {word_addr, 2'b00}, data, {28'b0, strobes});
    end
  end
endmodule

bind r86_core video_box watch_video(
    .clock(clock), .reset(reset), .valid(io_s_valid), .word_addr(io_s_word),
    .data(io_s_data), .strobes(io_s_strb));
