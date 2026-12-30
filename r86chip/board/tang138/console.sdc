create_clock -name clk_in -period 20.000 [get_ports {clk_in}]
set_false_path -to [get_pins {lock_meta/D}]
create_generated_clock -name core_clk -source [get_ports {clk_in}] -divide_by 50 -multiply_by 60 [get_pins {clock_gen/u_pll/PLL_inst/CLKOUT0}]
set_clock_uncertainty 0.950 -setup -from [get_clocks {core_clk}]
report_timing -setup -max_paths 450
