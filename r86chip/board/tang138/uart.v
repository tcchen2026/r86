// 1 Mbaud 8N1. The clock rate in MHz is also the clocks per bit.
module tang_uart #(parameter integer MHZ = 50)(
    input clk, input reset, input rx, output tx,
    output reg [7:0] received, output reg strobe,
    input [7:0] send, input valid, output ready
);
    reg [1:0] sync_rx;
    reg [3:0] rb, tb;
    reg [5:0] rt, tt;
    reg [9:0] shift;
    assign ready = tb == 0;
    assign tx = ready || shift[0];

    always @(posedge clk) begin
        sync_rx <= {sync_rx[0],rx};
        strobe <= 0;
        if (reset) begin
            rb <= 0;
            tb <= 0;
        end else begin
            if (rb == 0) begin
                if (!sync_rx[1]) begin
                    rb <= 10;
                    rt <= MHZ/2-1;
                end
            end else if (rt != 0) rt <= rt - 1'b1;
            else begin
                rt <= MHZ-1;
                rb <= rb - 1'b1;
                if (rb == 10) begin
                    if (sync_rx[1]) rb <= 0;
                end else if (rb == 1) strobe <= sync_rx[1];
                else received <= {sync_rx[1],received[7:1]};
            end
            if (ready) begin
                if (valid) begin
                    shift <= {1'b1,send,1'b0};
                    tt <= MHZ-1;
                    tb <= 10;
                end
            end else if (tt != 0) tt <= tt - 1'b1;
            else begin
                shift <= {1'b1,shift[9:1]};
                tt <= MHZ-1;
                tb <= tb - 1'b1;
            end
        end
    end
endmodule
