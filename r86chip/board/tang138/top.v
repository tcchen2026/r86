// One JTAG load suffices for repeated RAM uploads, CPU resets and runs.
module top(
    input clk_in, input uart_rx, output uart_tx,
    output sd_clk, sd_cs, sd_ras, sd_cas, sd_we,
    output [1:0] sd_ba, output [12:0] sd_a, output [1:0] sd_dm,
    inout [15:0] sd_dq
);
    localparam MHZ = 60;
    wire clk,locked,lock_stage;
    TangClock clock_gen(.clkin(clk_in),.init_clk(clk_in),.dt0(4'b0),.clkout0(clk),.lock(locked));
    // Only the first sampling register sees asynchronous PLL lock.
    DFF lock_meta(.D(locked),.CLK(clk),.Q(lock_stage));
    reg [15:0] powerup=0;
    always @(posedge clk) powerup <= {powerup[14:0],lock_stage};
    wire reset = !powerup[15];

    wire sd_ready,sd_start,sd_write,sd_done,sd_valid;
    wire [19:0] line;
    wire [255:0] sd_in;
    wire [31:0] sd_out;
    tang_sdram #(.MHZ(MHZ)) ram(
        clk,reset,sd_start,sd_write,line,sd_in,sd_done,sd_valid,sd_out,sd_ready,
        sd_clk,sd_cs,sd_ras,sd_cas,sd_we,sd_ba,sd_a,sd_dm,sd_dq);

    localparam ADDR_BITS = 25;
    localparam [31:0] SIGNATURE = 32'h43363852;
    `include "monitor.vh"
endmodule
