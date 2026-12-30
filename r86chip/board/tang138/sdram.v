// Tang Console SDRAM0. One aligned 32-byte line at a time.
// Hold request, line and write until done. Reads return one word
// every two clocks and assert done alongside the eighth word.
module tang_sdram #(parameter integer MHZ = 60)(
    input clk, input reset,
    input request, input write, input [19:0] line, input [255:0] wdata,
    output reg done, output reg valid, output reg [31:0] rdata, output reg initialized,
    output sd_clk, sd_cs, sd_ras, sd_cas, sd_we,
    output reg [1:0] sd_ba, output reg [12:0] sd_a, output [1:0] sd_dm,
    inout [15:0] sd_dq
);
    localparam NOP=4'b0111, ACT=4'b0011, RD=4'b0101, WR=4'b0100,
               PRE=4'b0010, REF=4'b0001, MODE=4'b0000;
    reg [3:0] command;
    reg drive;
    reg [15:0] dout, capture;
    reg [255:0] send;
    assign {sd_cs,sd_ras,sd_cas,sd_we} = command;
    assign sd_dq = drive ? dout : 16'hzzzz;
    assign sd_dm = {2{!initialized}};

    // Launch commands on the falling SDRAM edge. Sample returning
    // DQ on the following rising SDRAM edge, before the pin changes.
    ODDR forward(.Q0(sd_clk),.Q1(),.CLK(clk),.D0(1'b0),.D1(1'b1),.TX(1'b0));
    always @(negedge clk) capture <= sd_dq;

    reg [13:0] startup;
    reg [8:0] age;
    reg [4:0] step;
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
                12800: begin command <= PRE; sd_a <= 13'h400; end
                12805,12810,12815,12820,12825,12830,12835,12840: command <= REF;
                // Sequential BL8, CL2, burst writes.
                12845: begin command <= MODE; sd_a <= 13'h023; end
                12850: initialized <= 1;
            endcase
        end else begin
            age <= age + 1'b1;
            if (step == 0) begin
                // Reserve a whole transfer before the refresh deadline.
                if (age >= (MHZ*15/2 - 28)) begin
                    command <= REF;
                    age <= 0;
                    refresh <= 1;
                    step <= 1;
                end else if (request && !done) begin
                    command <= ACT;
                    sd_ba <= line[19:18];
                    sd_a <= line[17:5];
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
                // The second burst auto-precharges the bank.
                if (step == 2 || step == 10) begin
                    command <= write ? WR : RD;
                    sd_a <= {2'b0,step[3],1'b0,line[4:0],step[3],3'b0};
                end
                if (write && step >= 2 && step < 18) begin
                    drive <= 1;
                    dout <= send[15:0];
                    send <= send >> 16;
                end
                if (!write && step >= 5) begin
                    rdata <= {capture,rdata[31:16]};
                    valid <= !step[0];
                end
                if (step == (write ? 21 : 20)) begin
                    done <= 1;
                    step <= 0;
                end
            end
        end
    end
endmodule
