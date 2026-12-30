// GW2AR-18 SiP. Four banks of 2048 rows and 256 columns of 32 bits.
// Each aligned line is one sequential BL8 transfer with auto-precharge.
module nano_sdram #(parameter integer MHZ = 27)(
    input clk, reset, request, write, input [17:0] line, input [255:0] wdata,
    output reg done, valid, output reg [31:0] rdata, output reg initialized,
    output sd_clk, sd_cke, sd_cs, sd_ras, sd_cas, sd_we,
    output reg [1:0] sd_ba, output reg [10:0] sd_a, output [3:0] sd_dm,
    inout [31:0] sd_dq
);
    localparam NOP=4'b0111, ACT=4'b0011, RD=4'b0101, WR=4'b0100,
               PRE=4'b0010, REF=4'b0001, MODE=4'b0000;
    reg [3:0] command;
    reg drive;
    reg [31:0] dout, capture;
    reg [255:0] send;
    assign {sd_cs,sd_ras,sd_cas,sd_we} = command;
    assign sd_cke = 1'b1;
    assign sd_dq = drive ? dout : 32'bz;
    assign sd_dm = {4{!initialized}};
    ODDR forward(.Q0(sd_clk),.Q1(),.CLK(clk),.D0(1'b0),.D1(1'b1),.TX(1'b0));
    // Capture before the SDRAM drives its next word, then return on the
    // CPU clock. A half-cycle from launch was marginal on the first beat.
    always @(negedge clk) capture <= sd_dq;

    reg [13:0] startup;
    reg [8:0] age;
    reg [3:0] step;
    reg refresh;
    always @(posedge clk) begin
        done <= 0;
        valid <= 0;
        command <= NOP;
        drive <= 0;
        if (reset) begin
            sd_ba <= 0;
            sd_a <= 0;
            startup <= 0;
            initialized <= 0;
            step <= 0;
            age <= 0;
            refresh <= 0;
        end else if (!initialized) begin
            startup <= startup + 1'b1;
            case (startup)
                12800: begin command <= PRE; sd_a <= 11'h400; end
                12805,12810,12815,12820,12825,12830,12835,12840: command <= REF;
                12845: begin command <= MODE; sd_a <= 11'h023; end
                12850: initialized <= 1;
            endcase
        end else begin
            age <= age + 1'b1;
            if (step == 0) begin
                if (age >= MHZ*15/2 - 16) begin
                    command <= REF;
                    age <= 0;
                    refresh <= 1;
                    step <= 1;
                end else if (request && !done) begin
                    command <= ACT;
                    sd_ba <= line[17:16];
                    sd_a <= line[15:5];
                    send <= wdata;
                    step <= 1;
                end
            end else if (refresh) begin
                step <= step + 1'b1;
                if (step == 4) begin
                    step <= 0;
                    refresh <= 0;
                end
            end else begin
                step <= step + 1'b1;
                if (step == 2) begin
                    command <= write ? WR : RD;
                    sd_a <= {3'b100,line[4:0],3'b0};
                end
                if (write && step >= 2 && step < 10) begin
                    drive <= 1;
                    dout <= send[31:0];
                    send <= send >> 32;
                end
                if (!write && step >= 5) begin
                    rdata <= capture;
                    valid <= 1;
                end
                if (step == 12) begin
                    done <= 1;
                    step <= 0;
                end
            end
        end
    end
endmodule
