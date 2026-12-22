"""Single-validator disk model from sizes.csv (compacted bytes) and the 3-year pruning simulation."""
FULL_BLOCK=6486; TX_PERM,TX_SIG=4130,3970; ESC_PERM,ESC_SIG=4950,5250; RC_PERM,RC_FULL=16700,24800; RC_SIG=RC_FULL-RC_PERM
TASK_PERM=ESC_PERM+RC_PERM; TASK_SIG=ESC_SIG+RC_SIG; DAY=86400; WIN=7*DAY
IDLE={1:3090,2:2551,6:2201,12:2130,24:2088,36:2070}
# holdout: mixed load, not used for the fit
esc=13143+25725*2; tr=25843+25856*2; kept=(51659+51581/3)/2
pred=41.69e6+tr*TX_PERM+esc*ESC_PERM+13174*RC_PERM+kept*(TX_SIG+ESC_SIG)
print(f"holdout predicted {pred/1e6:.0f} MB, measured 1213 MB, error {pred/1213468672*100-100:+.1f}%")
print(f"task permanent {TASK_PERM} B, 7-day signatures {TASK_SIG} B")
rates=[0,1,5,7,74,280]; print("months",*[f"{r}/s" for r in rates],sep="\t")
for m,b in IDLE.items():
    t=m*30.4375*DAY; row=[(WIN*FULL_BLOCK+(t-WIN)*b+r*t*TASK_PERM+r*WIN*TASK_SIG)/1e9 for r in rates]
    print(m,*[f"{x:.0f} GB" if x<1000 else f"{x/1000:.1f} TB" for x in row],sep="\t")
